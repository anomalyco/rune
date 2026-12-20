//! Unit tests for macOS `NSAccessibility` keyboard shortcut attributes and attribute names.

use std::rc::Rc;

use rune_objc::foundation::{NSArray, NSNumber};
use rune_objc::{AnyObject, BOOL, NSString, Retained, Sel, Weak, class, from_objc_bool, msg_send, sel};

use crate::{A11yTree, ActionHandler, ActionRequest, Node, NodeId, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind};

use super::context::{ActionHandlerWrapper, Context};
use super::node::PlatformNode;
use super::{is_kind_of, ns_string};

struct NoopActions;

impl ActionHandler for NoopActions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Rc<Context> {
    let tree = A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        true,
    );
    Context::new(Weak::default(), tree, Rc::new(ActionHandlerWrapper::new(NoopActions)))
}

fn platform_node(ctx: &Rc<Context>, target: NodeId) -> Retained<PlatformNode> {
    let id = ctx.read_tree().node_by_id(target).expect("missing node").id();
    ctx.get_or_create_platform_node(id)
}

fn allowed(node: &PlatformNode, selector: Sel) -> bool {
    // SAFETY: macOS test invoking `isAccessibilitySelectorAllowed:` on a live `PlatformNode`.
    let ok: BOOL = unsafe { msg_send![node, isAccessibilitySelectorAllowed: selector] };
    from_objc_bool(ok)
}

fn raw_attr(node: &PlatformNode, name: *const AnyObject) -> Option<Retained<AnyObject>> {
    // SAFETY: `node` is live and `name` is a process-lifetime `NSString *`.
    let raw: *mut AnyObject = unsafe { msg_send![node, accessibilityAttributeValue: name] };
    // SAFETY: `raw` is null or a valid `+0` Objective-C object.
    unsafe { Retained::retain_raw(raw) }
}

fn attr_str(node: &PlatformNode, name: *const AnyObject) -> Option<String> {
    let obj = raw_attr(node, name)?;
    assert!(is_kind_of(&obj, class!(NSString)), "expected NSString attribute");
    // SAFETY: Verified `NSString` via `isKindOfClass:` above.
    Some(unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) })
}

fn attr_u32(node: &PlatformNode, name: *const AnyObject) -> Option<u32> {
    let obj = raw_attr(node, name)?;
    assert!(is_kind_of(&obj, class!(NSNumber)), "expected NSNumber attribute");
    // SAFETY: Verified `NSNumber` via `isKindOfClass:` above.
    Some(unsafe { &*obj.as_ptr().cast::<NSNumber>() }.unsigned_int_value())
}

fn attr_i32(node: &PlatformNode, name: *const AnyObject) -> Option<i32> {
    let obj = raw_attr(node, name)?;
    assert!(is_kind_of(&obj, class!(NSNumber)), "expected NSNumber attribute");
    // SAFETY: Verified `NSNumber` via `isKindOfClass:` above.
    Some(unsafe { &*obj.as_ptr().cast::<NSNumber>() }.int_value())
}

fn attr_names(node: &PlatformNode) -> Vec<String> {
    // SAFETY: `node` is a live `PlatformNode` responding to `accessibilityAttributeNames`.
    let raw: *mut NSArray = unsafe { msg_send![node, accessibilityAttributeNames] };
    // SAFETY: `raw` is null or a valid `+0` `NSArray *`.
    let Some(arr) = (unsafe { Retained::retain_raw(raw) }) else { return Vec::new() };
    arr.to_vec()
        .into_iter()
        .filter(|obj| is_kind_of(obj, class!(NSString)))
        // SAFETY: Verified `NSString` via `isKindOfClass:` above.
        .map(|obj| unsafe { NSString::read_ptr(obj.as_ptr().cast_const()) })
        .collect()
}

fn item(role: Role, shortcut: Option<&str>) -> Node {
    let mut n = Node::new(role);
    n.set_label("Action");
    if let Some(s) = shortcut { n.set_keyboard_shortcut(s); }
    n
}

#[test]
fn macos_menu_item_single_chord_exposes_cmd_attributes_without_key_shortcuts() {
    let mut root = Node::new(Role::Window);
    root.set_children((1..=5).map(NodeId).collect::<Vec<_>>());
    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), item(Role::MenuItem, Some("⌘B"))),
        (NodeId(2), item(Role::MenuItem, Some("⌃⌘F"))),
        (NodeId(3), item(Role::MenuItemCheckBox, Some("Ctrl+S"))),
        (NodeId(4), item(Role::MenuItemRadio, Some("F5"))),
        (NodeId(5), item(Role::MenuListOption, Some("⌘⌫"))),
    ]);

    let cases: &[(u64, &str, u32, Option<i32>)] = &[
        (1, "B", 0, None),
        (2, "F", 4, None),
        (3, "S", 12, None),
        (4, "\u{f708}", 8, Some(0x73)),
        (5, "\u{08}", 0, Some(0x17)),
    ];
    for &(id, ch, mods, glyph) in cases {
        let node = platform_node(&ctx, NodeId(id));
        assert!(allowed(&node, sel!(accessibilityAttributeValue:)));
        assert!(allowed(&node, sel!(accessibilityAttributeNames)));
        assert_eq!(attr_str(&node, ns_string!("AXMenuItemCmdChar")).as_deref(), Some(ch));
        assert_eq!(attr_u32(&node, ns_string!("AXMenuItemCmdModifiers")), Some(mods));
        assert_eq!(attr_i32(&node, ns_string!("AXMenuItemCmdGlyph")), glyph);
        assert!(raw_attr(&node, ns_string!("AXKeyShortcutsValue")).is_none());

        let names = attr_names(&node);
        assert_eq!(names.iter().filter(|n| n.as_str() == "AXMenuItemCmdChar").count(), 1);
        assert_eq!(names.iter().filter(|n| n.as_str() == "AXMenuItemCmdModifiers").count(), 1);
        assert_eq!(
            names.iter().filter(|n| n.as_str() == "AXMenuItemCmdGlyph").count(),
            usize::from(glyph.is_some()),
        );
        assert!(!names.iter().any(|n| n == "AXKeyShortcutsValue"));
    }
}

#[test]
fn macos_multi_chord_button_and_blank_shortcut_mapping() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), item(Role::MenuItem, Some("⌘K ⌘S"))),
        (NodeId(2), item(Role::Button, Some("⌘S"))),
        (NodeId(3), item(Role::MenuItem, Some("   "))),
    ]);

    for (id, want) in [(1, "Command+K Command+S"), (2, "Command+S")] {
        let node = platform_node(&ctx, NodeId(id));
        assert!(allowed(&node, sel!(accessibilityAttributeValue:)));
        assert!(allowed(&node, sel!(accessibilityAttributeNames)));
        assert_eq!(attr_str(&node, ns_string!("AXKeyShortcutsValue")).as_deref(), Some(want));
        assert!(raw_attr(&node, ns_string!("AXMenuItemCmdChar")).is_none());
        assert!(raw_attr(&node, ns_string!("AXMenuItemCmdModifiers")).is_none());
        assert!(raw_attr(&node, ns_string!("AXMenuItemCmdGlyph")).is_none());
        let names = attr_names(&node);
        assert_eq!(names.iter().filter(|n| n.as_str() == "AXKeyShortcutsValue").count(), 1);
        assert!(!names.iter().any(|n| n == "AXMenuItemCmdChar"));
    }

    let blank = platform_node(&ctx, NodeId(3));
    assert!(!allowed(&blank, sel!(accessibilityAttributeValue:)));
    assert!(!allowed(&blank, sel!(accessibilityAttributeNames)));
    for key in [
        ns_string!("AXMenuItemCmdChar"),
        ns_string!("AXMenuItemCmdModifiers"),
        ns_string!("AXMenuItemCmdGlyph"),
        ns_string!("AXKeyShortcutsValue"),
    ] {
        assert!(raw_attr(&blank, key).is_none());
    }
}

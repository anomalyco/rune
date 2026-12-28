//! Unit tests for macOS `Role::Mark` and `AXHighlight` attributed-string runs.

#![allow(unsafe_code, clippy::undocumented_unsafe_blocks)]

use std::ptr;
use std::rc::Rc;

use rune_objc::app_kit::NSAccessibilityGroupRole;
use rune_objc::foundation::{NSAttributedString, NSInteger, NSNumber, NSRange};
use rune_objc::{AnyObject, BOOL, NSString, Retained, Weak, class, from_objc_bool, msg_send};

use crate::macos::ns_string;
use crate::{
    A11yTree, ActionHandler, ActionRequest, Node, NodeId, Role, TextPosition, TextSelection,
    TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::super::PlatformNode;
use super::super::super::context::{ActionHandlerWrapper, Context};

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

fn attr_bool_at(
    attr_str: &NSAttributedString,
    key: *const AnyObject,
    index: usize,
) -> (Option<bool>, NSRange) {
    let mut eff = NSRange::new(0, 0);
    let raw: *mut AnyObject = unsafe {
        msg_send![attr_str, attribute: key, atIndex: index, effectiveRange: &raw mut eff]
    };
    let val = unsafe { Retained::retain_raw(raw) };
    let flag = val.map(|obj| {
        let is_number: BOOL =
            unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSNumber))] };
        assert!(from_objc_bool(is_number), "expected NSNumber attribute");
        let number = unsafe { &*obj.as_ptr().cast::<NSNumber>() };
        number.bool_value()
    });
    (flag, eff)
}

fn style_span(node: &PlatformNode, index: NSInteger) -> (usize, usize) {
    let r: NSRange = unsafe { msg_send![node, accessibilityStyleRangeForIndex: index] };
    (r.location, r.length)
}

#[test]
fn mark_role_and_highlighted_runs_expose_ax_highlight() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(20)]);

    let mut mark = Node::new(Role::Mark);
    mark.set_label("match");

    let mut custom_mark = Node::new(Role::Mark);
    custom_mark.set_label("custom");
    custom_mark.set_role_description("search hit");

    let mut para = Node::new(Role::Label);
    para.set_value("Hi world!");
    para.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    let mut r0 = Node::new(Role::TextRun);
    r0.set_value("Hi ");
    r0.set_character_lengths(vec![1; 3]);
    r0.set_next_on_line(NodeId(11));
    let mut r1 = Node::new(Role::TextRun);
    r1.set_value("world");
    r1.set_character_lengths(vec![1; 5]);
    r1.set_previous_on_line(NodeId(10));
    r1.set_next_on_line(NodeId(12));
    r1.set_is_highlighted();
    let mut r2 = Node::new(Role::TextRun);
    r2.set_value("!");
    r2.set_character_lengths(vec![1]);
    r2.set_previous_on_line(NodeId(11));

    let mut lf = Node::new(Role::MultilineTextInput);
    lf.set_value("Hi world ok");
    lf.set_children(vec![NodeId(21)]);
    lf.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(20), character_index: 0 },
        focus: TextPosition { node: NodeId(20), character_index: 0 },
    });
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name("\x1frune-lines");
    lbox.set_author_id("88:0");
    lbox.set_children(vec![NodeId(22), NodeId(23)]);
    let (mut seg0, mut seg1) = (Node::new(Role::GenericContainer), Node::new(Role::GenericContainer));
    for (seg, span) in [(&mut seg0, "0:3"), (&mut seg1, "3:8")] {
        seg.set_class_name("\x1frune-line");
        seg.set_author_id(span);
    }
    seg0.set_next_on_line(NodeId(23));
    seg1.set_previous_on_line(NodeId(22));
    seg1.set_is_highlighted();

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), mark),
        (NodeId(2), custom_mark),
        (NodeId(3), para),
        (NodeId(10), r0),
        (NodeId(11), r1),
        (NodeId(12), r2),
        (NodeId(20), lf),
        (NodeId(21), lbox),
        (NodeId(22), seg0),
        (NodeId(23), seg1),
    ]);

    let mark_el = ctx.get_or_create_platform_node(NodeId(1));
    let role_ptr: *const AnyObject = unsafe { msg_send![&*mark_el, accessibilityRole] };
    assert_eq!(unsafe { NSString::read_ptr(role_ptr) }, unsafe { NSString::read_ptr(NSAccessibilityGroupRole) });
    let desc_ptr: *const AnyObject = unsafe { msg_send![&*mark_el, accessibilityRoleDescription] };
    assert!(!desc_ptr.is_null());
    assert_eq!(unsafe { NSString::read_ptr(desc_ptr) }, "highlight");

    let custom_el = ctx.get_or_create_platform_node(NodeId(2));
    let cdesc_ptr: *const AnyObject = unsafe { msg_send![&*custom_el, accessibilityRoleDescription] };
    assert_eq!(unsafe { NSString::read_ptr(cdesc_ptr) }, "search hit");

    let hl_key = ns_string!("AXHighlight");
    let para_el = ctx.get_or_create_platform_node(NodeId(3));
    let raw: *mut NSAttributedString =
        unsafe { msg_send![&*para_el, accessibilityAttributedStringForRange: NSRange::new(0, 9)] };
    let attr = unsafe { Retained::retain_raw(raw) }.expect("attributed string");
    assert_eq!(attr.string().to_string(), "Hi world!");
    let (h0, e0) = attr_bool_at(&attr, hl_key, 0);
    assert_eq!((h0, e0.location, e0.length), (None, 0, 3));
    let (h1, e1) = attr_bool_at(&attr, hl_key, 3);
    assert_eq!((h1, e1.location, e1.length), (Some(true), 3, 5));
    let (h2, e2) = attr_bool_at(&attr, hl_key, 8);
    assert_eq!((h2, e2.location, e2.length), (None, 8, 1));
    assert_eq!((style_span(&para_el, 0), style_span(&para_el, 4), style_span(&para_el, 8)), ((0, 3), (3, 5), (8, 1)));

    let long_el = ctx.get_or_create_platform_node(NodeId(20));
    let lraw: *mut NSAttributedString =
        unsafe { msg_send![&*long_el, accessibilityAttributedStringForRange: NSRange::new(0, 11)] };
    let lattr = unsafe { Retained::retain_raw(lraw) }.expect("long attributed string");
    assert_eq!(attr_bool_at(&lattr, hl_key, 0).0, None);
    assert_eq!(attr_bool_at(&lattr, hl_key, 4).0, Some(true));
    assert_eq!(attr_bool_at(&lattr, hl_key, 9).0, None);
    assert_eq!((style_span(&long_el, 1), style_span(&long_el, 4), style_span(&long_el, 9)), ((0, 3), (3, 5), (8, 3)));
}

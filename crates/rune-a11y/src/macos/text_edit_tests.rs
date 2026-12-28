//! macOS `setAccessibilitySelectedText:` and `accessibilityVisibleCharacterRange` selector tests.

#![allow(unsafe_code, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;

use rune_objc::foundation::{NSNumber, NSRange};
use rune_objc::{AnyObject, BOOL, NSString, Retained, Sel, Weak, from_objc_bool, msg_send, sel};

use crate::{
    A11yTree, Action, ActionData, ActionHandler, ActionRequest, Node, NodeId, Rect, Role,
    TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::super::super::context::{ActionHandlerWrapper, Context};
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
    let ok: BOOL = unsafe { msg_send![node, isAccessibilitySelectorAllowed: selector] };
    from_objc_bool(ok)
}

#[test]
fn set_selected_text_dispatches_replace_selected_text_only_on_editable_fields() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1), NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);

    let mut editable = Node::new(Role::TextInput);
    editable.set_bounds(Rect::new(10.0, 10.0, 200.0, 40.0));
    editable.set_value("some words");
    editable.set_children(vec![NodeId(2)]);
    editable.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(2), character_index: 0 },
        focus: TextPosition { node: NodeId(2), character_index: 4 },
    });
    editable.add_action(Action::SetValue);
    editable.add_action(Action::SetTextSelection);
    editable.add_action(Action::ReplaceSelectedText);
    editable.add_action(Action::Focus);

    let mut run = Node::new(Role::TextRun);
    run.set_bounds(Rect::new(10.0, 10.0, 200.0, 40.0));
    run.set_value("some words");
    run.set_character_lengths(vec![1; 10]);

    let mut read_only = Node::new(Role::TextInput);
    read_only.set_read_only();
    read_only.add_action(Action::ReplaceSelectedText);

    let mut disabled = Node::new(Role::TextInput);
    disabled.set_disabled();
    disabled.add_action(Action::ReplaceSelectedText);

    let mut set_value_only = Node::new(Role::TextInput);
    set_value_only.add_action(Action::SetValue);

    let mut label = Node::new(Role::Label);
    label.set_value("static");

    let (ctx, actions) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), editable),
            (NodeId(2), run),
            (NodeId(3), read_only),
            (NodeId(4), disabled),
            (NodeId(5), set_value_only),
            (NodeId(6), label),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });

    let ed = platform_node(&ctx, NodeId(1));
    assert!(allowed(&ed, sel!(setAccessibilitySelectedText:)));
    assert!(allowed(&ed, sel!(accessibilityVisibleCharacterRange)));

    let visible: NSRange = unsafe { msg_send![&*ed, accessibilityVisibleCharacterRange] };
    assert_eq!(visible, NSRange::new(0, 10));

    let more = NSString::from_str("more");
    unsafe {
        let () = msg_send![&*ed, setAccessibilitySelectedText: more.as_objc_ptr()];
        let () = msg_send![&*ed, setAccessibilitySelectedText: ptr::null::<AnyObject>()];
        let num = NSNumber::new_i32(7);
        let () = msg_send![&*ed, setAccessibilitySelectedText: num.as_any_object()];
    }
    {
        let recorded = actions.borrow();
        assert_eq!(recorded.len(), 1);
        assert_eq!(recorded[0].action, Action::ReplaceSelectedText);
        assert_eq!(recorded[0].target_node, NodeId(1));
        assert_eq!(recorded[0].data, Some(ActionData::Value("more".into())));
    }

    for id in [NodeId(3), NodeId(4), NodeId(5), NodeId(6)] {
        let node = platform_node(&ctx, id);
        assert!(
            !allowed(&node, sel!(setAccessibilitySelectedText:)),
            "{id:?} must not allow setAccessibilitySelectedText:"
        );
        let before = actions.borrow().len();
        unsafe {
            let () = msg_send![&*node, setAccessibilitySelectedText: more.as_objc_ptr()];
        }
        assert_eq!(actions.borrow().len(), before, "{id:?} must not dispatch ReplaceSelectedText");
    }
}

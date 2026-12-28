#![allow(unsafe_code, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::ptr;
use std::rc::Rc;

use rune_objc::foundation::{NSNumber, NSRange};
use rune_objc::{AnyObject, BOOL, NSString, Sel, Weak, from_objc_bool, msg_send, sel};

use crate::long_text::{LINE_CLASS, LINES_BOX_CLASS};
use crate::{
    A11yTree, Action, ActionData, ActionHandler, ActionRequest, Node, NodeId, Rect, Role,
    TextPosition, TextSelection, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::super::super::context::{ActionHandlerWrapper, Context};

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

fn make_run(text: &str, bounds: Rect) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_bounds(bounds);
    run.set_value(text);
    run.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    run
}

fn make_field_tree(
    read_only: bool,
    disabled: bool,
    with_replace: bool,
) -> TreeUpdate {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1)]);

    let mut field = Node::new(Role::TextInput);
    field.set_bounds(Rect::new(10.0, 10.0, 200.0, 40.0));
    field.set_value("some words");
    field.set_children(vec![NodeId(2)]);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(2), character_index: 0 },
        focus: TextPosition { node: NodeId(2), character_index: 4 },
    });
    field.add_action(Action::SetValue);
    field.add_action(Action::SetTextSelection);
    if with_replace {
        field.add_action(Action::ReplaceSelectedText);
    }
    if read_only {
        field.set_read_only();
    }
    if disabled {
        field.set_disabled();
    }

    let run = make_run("some words", Rect::new(10.0, 10.0, 200.0, 40.0));
    TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field), (NodeId(2), run)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    }
}

fn allows(obj: *mut AnyObject, selector: Sel) -> bool {
    let ok: BOOL = unsafe { msg_send![obj, isAccessibilitySelectorAllowed: selector] };
    from_objc_bool(ok)
}

#[test]
fn set_selected_text_dispatches_replace_selected_text_on_editable_field() {
    let (ctx, actions) = make_context(make_field_tree(false, false, true));
    let field = ctx.get_or_create_platform_node(NodeId(1));
    let obj = field.as_objc_ptr();

    assert!(allows(obj, sel!(setAccessibilitySelectedText:)));

    let replacement = NSString::from_str("more");
    let number = NSNumber::new_f64(42.0);
    unsafe {
        let (): () = msg_send![obj, setAccessibilitySelectedText: replacement.as_objc_ptr()];
        let (): () = msg_send![obj, setAccessibilitySelectedText: ptr::null::<AnyObject>()];
        let (): () = msg_send![obj, setAccessibilitySelectedText: ptr::from_ref(number.as_any_object())];
    }

    let recorded = actions.borrow();
    assert_eq!(recorded.len(), 1);
    assert_eq!(
        recorded[0],
        ActionRequest {
            action: Action::ReplaceSelectedText,
            target_tree: TreeId::ROOT,
            target_node: NodeId(1),
            data: Some(ActionData::Value("more".into())),
        }
    );
}

#[test]
fn set_selected_text_rejected_when_read_only_disabled_or_unsupported() {
    for (read_only, disabled, with_replace) in [
        (true, false, true),
        (false, true, true),
        (false, false, false),
    ] {
        let (ctx, actions) = make_context(make_field_tree(read_only, disabled, with_replace));
        let field = ctx.get_or_create_platform_node(NodeId(1));
        let obj = field.as_objc_ptr();

        assert!(
            !allows(obj, sel!(setAccessibilitySelectedText:)),
            "read_only={read_only} disabled={disabled} with_replace={with_replace}"
        );
        let replacement = NSString::from_str("nope");
        unsafe {
            let (): () = msg_send![obj, setAccessibilitySelectedText: replacement.as_objc_ptr()];
        }
        assert!(actions.borrow().is_empty());
    }
}

#[test]
fn visible_character_range_reports_visible_runs_in_utf16() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1)]);

    let mut area = Node::new(Role::MultilineTextInput);
    area.set_bounds(Rect::new(0.0, 20.0, 200.0, 60.0));
    area.set_clips_children();
    area.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);

    // Line 1 is scrolled above the field, line 2 (with a surrogate-pair emoji) is visible,
    // and line 3 is scrolled below the field.
    let r1 = make_run("top\n", Rect::new(0.0, 0.0, 200.0, 20.0));
    let r2 = make_run("hi 😀\n", Rect::new(0.0, 20.0, 200.0, 40.0));
    let r3 = make_run("bot", Rect::new(0.0, 60.0, 200.0, 80.0));

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), area),
            (NodeId(2), r1),
            (NodeId(3), r2),
            (NodeId(4), r3),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    let node = ctx.get_or_create_platform_node(NodeId(1));
    let obj = node.as_objc_ptr();

    assert!(allows(obj, sel!(accessibilityVisibleCharacterRange)));
    let range: NSRange = unsafe { msg_send![obj, accessibilityVisibleCharacterRange] };
    assert_eq!(range, NSRange::new(4, 6));
}

#[test]
fn visible_character_range_covers_long_text_drawn_lines() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1)]);

    let content = "alpha\nbeta\ngamma\n";
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_bounds(Rect::new(0.0, 0.0, 200.0, 40.0));
    field.set_value(content);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 6 },
        focus: TextPosition { node: NodeId(1), character_index: 6 },
    });
    field.set_children(vec![NodeId(2)]);

    let mut lines_box = Node::new(Role::GenericContainer);
    lines_box.set_class_name(LINES_BOX_CLASS);
    lines_box.set_author_id("1:0");
    lines_box.set_children(vec![NodeId(3), NodeId(4)]);

    let mut line_beta = Node::new(Role::GenericContainer);
    line_beta.set_class_name(LINE_CLASS);
    line_beta.set_author_id("6:11");
    line_beta.set_bounds(Rect::new(0.0, 0.0, 200.0, 20.0));

    let mut line_gamma = Node::new(Role::GenericContainer);
    line_gamma.set_class_name(LINE_CLASS);
    line_gamma.set_author_id("11:17");
    line_gamma.set_bounds(Rect::new(0.0, 80.0, 200.0, 100.0));

    let (ctx, _) = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), field),
            (NodeId(2), lines_box),
            (NodeId(3), line_beta),
            (NodeId(4), line_gamma),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    let node = ctx.get_or_create_platform_node(NodeId(1));
    let obj = node.as_objc_ptr();

    assert!(allows(obj, sel!(accessibilityVisibleCharacterRange)));
    let range: NSRange = unsafe { msg_send![obj, accessibilityVisibleCharacterRange] };
    assert_eq!(range, NSRange::new(6, 5));
}

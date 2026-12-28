#![allow(unsafe_code, dead_code, unused_imports, clippy::undocumented_unsafe_blocks)]

use std::cell::RefCell;
use std::rc::Rc;

use std::ptr;

use rune_objc::foundation::{NSMutableDictionary, NSNumber};
use rune_objc::{BOOL, NSString, Weak, class, from_objc_bool, msg_send};

use crate::{
    A11yTree, ActionHandler, ActionRequest, Node, NodeId, Role, TextPosition, TextSelection,
    TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::super::context::{ActionHandlerWrapper, Context};
use super::super::text_change::{
    AX_TEXT_CHANGE_ELEMENT_KEY, AX_TEXT_EDIT_TYPE_KEY, AX_TEXT_SELECTION_CHANGED_FOCUS_KEY,
    AX_TEXT_SELECTION_DIRECTION_KEY, AX_TEXT_SELECTION_GRANULARITY_KEY,
    AX_TEXT_STATE_CHANGE_TYPE_KEY, AX_TEXT_STATE_SYNC_KEY, TextEditType, TextSelectionChange,
    TextSelectionDirection, TextSelectionGranularity, TextStateChangeType,
    build_text_selection_user_info,
};
use super::{EventGenerator, QueuedEvent};






struct NoopActions;
impl ActionHandler for NoopActions {
    fn do_action(&mut self, _request: ActionRequest) {}
}

fn make_context(update: TreeUpdate) -> Rc<Context> {
    let tree = A11yTree::new(update, true);
    Context::new(
        Weak::default(),
        tree,
        Rc::new(ActionHandlerWrapper::new(NoopActions)),
    )
}

fn collect_events(ctx: &Rc<Context>, update: TreeUpdate) -> Vec<QueuedEvent> {
    let mut events_gen = EventGenerator::new(Rc::clone(ctx));
    ctx.write_tree()
        .apply_update(update, &mut events_gen);
    events_gen.into_result().events
}

fn notifications(ctx: &Rc<Context>, update: TreeUpdate) -> Vec<(NodeId, String)> {
    let events = collect_events(ctx, update);
    let tree = ctx.read_tree();
        events
        .into_iter()
        .filter_map(|ev| match ev {
            QueuedEvent::Generic {
                node_id,
                notification,
            } => {
                let (local, _) = tree.locate_node(node_id)?;
                // SAFETY: `notification` maps to a non-null AppKit `NSString *` static.
                Some((local, unsafe { NSString::read_ptr(notification.as_ns_notification()) }))
            }
            _ => None,
        })
        .collect()
}

fn text_selection_changes(
    ctx: &Rc<Context>,
    update: TreeUpdate,
) -> Vec<(NodeId, TextSelectionChange)> {
    let events = collect_events(ctx, update);
    let tree = ctx.read_tree();
        events
        .into_iter()
        .filter_map(|ev| match ev {
            QueuedEvent::TextSelectionChanged { node_id, change } => {
                let (local, _) = tree.locate_node(node_id)?;
                Some((local, change))
            }
            _ => None,
        })
        .collect()
}

fn make_run(text: &str, word_starts: &[u8]) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(text);
    let lengths: Vec<u8> = text.chars().map(|c| c.len_utf8() as u8).collect();
    run.set_character_lengths(lengths);
    if !word_starts.is_empty() {
        run.set_word_starts(word_starts.to_vec());
    }
    run
}

fn make_sel(anchor_node: NodeId, anchor_idx: usize, focus_node: NodeId, focus_idx: usize) -> TextSelection {
    TextSelection {
        anchor: TextPosition {
            node: anchor_node,
            character_index: anchor_idx,
        },
        focus: TextPosition {
            node: focus_node,
            character_index: focus_idx,
        },
    }
}

fn make_single_line_input(
    text: &str,
    word_starts: &[u8],
    anchor: usize,
    focus: usize,
    focused_node: NodeId,
) -> Rc<Context> {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut input = Node::new(Role::TextInput);
    input.set_children(vec![NodeId(2)]);
    input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
    let run = make_run(text, word_starts);
    make_context(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), input), (NodeId(2), run)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: focused_node,
        kind: UpdateKind::Full,
    })
}

fn update_single_line_selection(
    ctx: &Rc<Context>,
    anchor: usize,
    focus: usize,
    focused_node: NodeId,
) -> Vec<(NodeId, TextSelectionChange)> {
    let mut input = Node::new(Role::TextInput);
    input.set_children(vec![NodeId(2)]);
    input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
    text_selection_changes(
        ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), input)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: focused_node,
            kind: UpdateKind::Incremental,
        },
    )
}

fn user_info_usize(dict: &NSMutableDictionary, key: &str) -> Option<usize> {
    let ns_key = NSString::from_str(key);
    let obj = dict.object_for_str_key(&ns_key)?;
    // SAFETY: `obj` is a live Objective-C object read from `userInfo`.
    let is_number: BOOL = unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSNumber))] };
    assert!(from_objc_bool(is_number), "expected NSNumber for key {key}");
    // SAFETY: Verified `NSNumber` via `isKindOfClass:` above.
    let number = unsafe { &*obj.as_ptr().cast::<NSNumber>() };
    Some(number.unsigned_integer_value())
}

fn user_info_bool(dict: &NSMutableDictionary, key: &str) -> Option<bool> {
    let ns_key = NSString::from_str(key);
    let obj = dict.object_for_str_key(&ns_key)?;
    // SAFETY: `obj` is a live Objective-C object read from `userInfo`.
    let is_number: BOOL = unsafe { msg_send![&obj, isKindOfClass: ptr::from_ref(class!(NSNumber))] };
    assert!(from_objc_bool(is_number), "expected NSNumber for key {key}");
    // SAFETY: Verified `NSNumber` via `isKindOfClass:` above.
    let number = unsafe { &*obj.as_ptr().cast::<NSNumber>() };
    Some(number.bool_value())
}

#[test]
fn row_expand_and_collapse_post_ax_notifications() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(4)]);
    let mut tree = Node::new(Role::Tree);
    tree.set_children(vec![NodeId(2), NodeId(3)]);
    let mut branch = Node::new(Role::TreeItem);
    branch.set_level(0);
    branch.set_expanded(false);
    let mut leaf = Node::new(Role::TreeItem);
    leaf.set_level(1);
    let mut btn = Node::new(Role::Button);
    btn.set_expanded(false);

    let ctx = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), tree),
            (NodeId(2), branch),
            (NodeId(3), leaf),
            (NodeId(4), btn),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(2),
        kind: UpdateKind::Full,
    });

    // Expand branch row -> AXRowExpanded; expand button -> no AXRowExpanded.
    let mut branch_open = Node::new(Role::TreeItem);
    branch_open.set_level(0);
    branch_open.set_expanded(true);
    let mut btn_open = Node::new(Role::Button);
    btn_open.set_expanded(true);
    let notes = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(2), branch_open), (NodeId(4), btn_open)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(notes, vec![(NodeId(2), "AXRowExpanded".to_string())]);

    // Collapse branch row -> AXRowCollapsed.
    let mut branch_closed = Node::new(Role::TreeItem);
    branch_closed.set_level(0);
    branch_closed.set_expanded(false);
    let notes = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(2), branch_closed)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(notes, vec![(NodeId(2), "AXRowCollapsed".to_string())]);
}

#[test]
fn caret_character_and_word_navigation_metadata() {
    let ctx = make_single_line_input("hello world foo", &[6, 12], 0, 0, NodeId(1));

    // Right arrow: 1 character forward.
    let changes = update_single_line_selection(&ctx, 1, 1, NodeId(1));
    assert_eq!(
        changes,
        vec![(
            NodeId(1),
            TextSelectionChange {
                change_type: TextStateChangeType::SelectionMove,
                direction: TextSelectionDirection::Next,
                granularity: TextSelectionGranularity::Character,
                edit_type: None,
                state_sync: false,
                changed_focus: false,
            }
        )]
    );

    // Left arrow: 1 character backward.
    let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
    assert_eq!(
        changes,
        vec![(
            NodeId(1),
            TextSelectionChange {
                change_type: TextStateChangeType::SelectionMove,
                direction: TextSelectionDirection::Previous,
                granularity: TextSelectionGranularity::Character,
                edit_type: None,
                state_sync: false,
                changed_focus: false,
            }
        )]
    );

    // Option+Right (macOS word-end): 0 -> 5 ("hello| world foo").
    let changes = update_single_line_selection(&ctx, 5, 5, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Second Option+Right across space: 5 -> 11 ("hello world| foo").
    let changes = update_single_line_selection(&ctx, 11, 11, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Option+Left backward word jump: 11 -> 6 ("hello |world foo").
    let changes = update_single_line_selection(&ctx, 6, 6, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Word-start forward jump: 6 -> 12 ("hello world |foo").
    let changes = update_single_line_selection(&ctx, 12, 12, NodeId(1));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Cmd+Left to line start: 12 -> 0.
    let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

    // Cmd+Right to line end: 0 -> 15.
    let changes = update_single_line_selection(&ctx, 15, 15, NodeId(1));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);
}

#[test]
fn multiline_line_and_document_navigation_metadata() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut input = Node::new(Role::MultilineTextInput);
    input.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
    input.set_text_selection(make_sel(NodeId(2), 2, NodeId(2), 2));
    let run0 = make_run("alpha beta\n", &[6]);
    let run1 = make_run("gamma delta\n", &[6]);
    let run2 = make_run("omega", &[]);

    let ctx = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), input),
            (NodeId(2), run0),
            (NodeId(3), run1),
            (NodeId(4), run2),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });

    let move_to = |node: NodeId, idx: usize| {
        let mut input = Node::new(Role::MultilineTextInput);
        input.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
        input.set_text_selection(make_sel(node, idx, node, idx));
        text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), input)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Incremental,
            },
        )
    };

    // Down arrow from line 0 col 2 to line 1 col 2.
    let changes = move_to(NodeId(3), 2);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

    // Up arrow from line 1 col 2 back to line 0 col 2.
    let changes = move_to(NodeId(2), 2);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

    // Cmd+Right on line 0 lands before '\n' (index 10).
    let changes = move_to(NodeId(2), 10);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

    // Cmd+Down across multiple lines to end of document.
    let changes = move_to(NodeId(4), 5);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);

    // Cmd+Up across multiple lines to start of document.
    let changes = move_to(NodeId(2), 0);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);
}

#[test]
fn selection_extension_shrink_and_collapse_metadata() {
    let ctx = make_single_line_input("hello world", &[6], 0, 0, NodeId(1));

    // Shift+Right: extend forward by 1 character (0..1).
    let changes = update_single_line_selection(&ctx, 0, 1, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Shift+Option+Right: extend forward to end of word (0..5).
    let changes = update_single_line_selection(&ctx, 0, 5, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Shift+Left: shrink non-empty selection by 1 character (0..4).
    let changes = update_single_line_selection(&ctx, 0, 4, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Right arrow collapses forward selection 0..4 to its right edge 4..4 -> Next.
    let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);

    // Shift+Left from caret 4..4 -> backward selection 4..3.
    let changes = update_single_line_selection(&ctx, 4, 3, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Shift+Right shrinks 1-char backward selection 4..3 back to caret 4..4 -> Next + Character.
    let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Cmd+A: select all (0..11) -> SelectionExtend + Document.
    let changes = update_single_line_selection(&ctx, 0, 11, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Document);

    // Left arrow collapses 0..11 to left edge 0..0 -> Previous.
    let changes = update_single_line_selection(&ctx, 0, 0, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);
}

#[test]
fn text_edits_emit_edit_state_change_and_edit_type() {
    let ctx = make_single_line_input("hell", &[], 4, 4, NodeId(1));

    let update_text = |text: &str, word_starts: &[u8], anchor: usize, focus: usize| {
        let mut input = Node::new(Role::TextInput);
        input.set_children(vec![NodeId(2)]);
        input.set_text_selection(make_sel(NodeId(2), anchor, NodeId(2), focus));
        let run = make_run(text, word_starts);
        text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), input), (NodeId(2), run)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Incremental,
            },
        )
    };

    // Typing a single character 'o' -> Edit + Typing + Next + Character.
    let changes = update_text("hello", &[], 5, 5);
    assert_eq!(
        changes,
        vec![(
            NodeId(1),
            TextSelectionChange {
                change_type: TextStateChangeType::Edit,
                direction: TextSelectionDirection::Next,
                granularity: TextSelectionGranularity::Character,
                edit_type: Some(TextEditType::Typing),
                state_sync: false,
                changed_focus: false,
            }
        )]
    );

    // Pasting " world" -> Edit + Insert + Next + Unknown.
    let changes = update_text("hello world", &[6], 11, 11);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Insert));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Unknown);

    // Single-character backspace -> Edit + Delete + Previous + Character.
    let changes = update_text("hello worl", &[6], 10, 10);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Select "worl" (6..10), then type '!' -> replaces selection with 1 char -> Edit + Typing.
    assert_eq!(update_single_line_selection(&ctx, 6, 10, NodeId(1)).len(), 1);
    let changes = update_text("hello !", &[6], 7, 7);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Typing));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
}

#[test]
fn multiline_line_deletion_and_emoji_character_steps() {
    // Removing a TextRun child while moving selection back to line 0 must still classify as Edit.
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut input = Node::new(Role::MultilineTextInput);
    input.set_children(vec![NodeId(2), NodeId(3)]);
    input.set_text_selection(make_sel(NodeId(3), 0, NodeId(3), 0));
    let run0 = make_run("a😀b
", &[]);
    let run1 = make_run("tail", &[]);
    let ctx = make_context(TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), input),
            (NodeId(2), run0),
            (NodeId(3), run1),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });

    // Delete line 1 (NodeId(3) removed) and move caret to end of line 0.
    let mut input_after = Node::new(Role::MultilineTextInput);
    input_after.set_children(vec![NodeId(2)]);
    input_after.set_text_selection(make_sel(NodeId(2), 3, NodeId(2), 3));
    let run0_after = make_run("a😀b", &[]);
    let changes = text_selection_changes(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), input_after), (NodeId(2), run0_after)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);

    // Move backward across 'b' (3 -> 2), then across surrogate-pair emoji '😀' (2 -> 1).
    let mut step1 = Node::new(Role::MultilineTextInput);
    step1.set_children(vec![NodeId(2)]);
    step1.set_text_selection(make_sel(NodeId(2), 2, NodeId(2), 2));
    let changes = text_selection_changes(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), step1)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    let mut step2 = Node::new(Role::MultilineTextInput);
    step2.set_children(vec![NodeId(2)]);
    step2.set_text_selection(make_sel(NodeId(2), 1, NodeId(2), 1));
    let changes = text_selection_changes(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), step2)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
    );
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
}

#[test]
fn double_click_word_selection_reports_word_granularity() {
    let ctx = make_single_line_input("hello world", &[6], 2, 2, NodeId(1));
    let changes = update_single_line_selection(&ctx, 0, 5, NodeId(1));
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);
}

#[test]
fn focus_change_and_readonly_set_sync_flags() {
    // Focus starts on window (NodeId(0)), then moves to input (NodeId(1)) alongside selection.
    let ctx = make_single_line_input("hello", &[], 0, 0, NodeId(0));
    let changes = update_single_line_selection(&ctx, 5, 5, NodeId(1));
    assert!(changes[0].1.changed_focus);
    assert!(changes[0].1.state_sync);

    // Subsequent move while already focused clears both flags.
    let changes = update_single_line_selection(&ctx, 4, 4, NodeId(1));
    assert!(!changes[0].1.changed_focus);
    assert!(!changes[0].1.state_sync);

    // Read-only text input sets state_sync = true even when focused.
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut ro = Node::new(Role::TextInput);
    ro.set_read_only();
    ro.set_children(vec![NodeId(2)]);
    ro.set_text_selection(make_sel(NodeId(2), 0, NodeId(2), 0));
    let run = make_run("hello", &[]);
    let ro_ctx = make_context(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), ro), (NodeId(2), run)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    let mut ro_next = Node::new(Role::TextInput);
    ro_next.set_read_only();
    ro_next.set_children(vec![NodeId(2)]);
    ro_next.set_text_selection(make_sel(NodeId(2), 1, NodeId(2), 1));
    let changes = text_selection_changes(
        &ro_ctx,
        TreeUpdate {
            nodes: vec![(NodeId(1), ro_next)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(!changes[0].1.changed_focus);
    assert!(changes[0].1.state_sync);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
}

#[test]
fn long_text_selection_and_edit_metadata() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("hello world\nsecond line");
    field.set_text_selection(make_sel(NodeId(1), 0, NodeId(1), 0));
    let ctx = make_context(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });

    let update_long = |text: &str, anchor: usize, focus: usize| {
        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value(text);
        field.set_text_selection(make_sel(NodeId(1), anchor, NodeId(1), focus));
        text_selection_changes(
            &ctx,
            TreeUpdate {
                nodes: vec![(NodeId(1), field)],
                tree: None,
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Incremental,
            },
        )
    };

    // Character forward.
    let changes = update_long("hello world\nsecond line", 1, 1);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionMove);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Word forward (1 -> 5, "hello| world").
    let changes = update_long("hello world\nsecond line", 5, 5);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Word);

    // Line down (line 0 -> line 1).
    let changes = update_long("hello world\nsecond line", 17, 17);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Line);

    // Extend forward by 1 char.
    let changes = update_long("hello world\nsecond line", 17, 18);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::SelectionExtend);
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Type '!' at end.
    assert_eq!(update_long("hello world\nsecond line", 23, 23).len(), 1);
    let changes = update_long("hello world\nsecond line!", 24, 24);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Typing));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Next);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);

    // Backspace '!'.
    let changes = update_long("hello world\nsecond line", 23, 23);
    assert_eq!(changes[0].1.change_type, TextStateChangeType::Edit);
    assert_eq!(changes[0].1.edit_type, Some(TextEditType::Delete));
    assert_eq!(changes[0].1.direction, TextSelectionDirection::Previous);
    assert_eq!(changes[0].1.granularity, TextSelectionGranularity::Character);
}

#[test]
fn user_info_dictionary_populates_expected_ax_keys() {
    let ctx = make_single_line_input("hello world", &[6], 0, 0, NodeId(1));
    let full_id = ctx.read_tree().focus().unwrap().id();
    let platform_node = ctx.get_or_create_platform_node(full_id);

    // Selection move dictionary: no AXTextEditType key.
    let move_change = TextSelectionChange {
        change_type: TextStateChangeType::SelectionMove,
        direction: TextSelectionDirection::Next,
        granularity: TextSelectionGranularity::Word,
        edit_type: None,
        state_sync: false,
        changed_focus: false,
    };
    let dict = build_text_selection_user_info(&platform_node, move_change);
    assert_eq!(
        user_info_usize(&dict, AX_TEXT_STATE_CHANGE_TYPE_KEY),
        Some(TextStateChangeType::SelectionMove as usize)
    );
    assert_eq!(
        user_info_usize(&dict, AX_TEXT_SELECTION_DIRECTION_KEY),
        Some(TextSelectionDirection::Next as usize)
    );
    assert_eq!(
        user_info_usize(&dict, AX_TEXT_SELECTION_GRANULARITY_KEY),
        Some(TextSelectionGranularity::Word as usize)
    );
    assert_eq!(user_info_bool(&dict, AX_TEXT_STATE_SYNC_KEY), Some(false));
    assert_eq!(
        user_info_bool(&dict, AX_TEXT_SELECTION_CHANGED_FOCUS_KEY),
        Some(false)
    );
    assert_eq!(user_info_usize(&dict, AX_TEXT_EDIT_TYPE_KEY), None);
    let elem_key = NSString::from_str(AX_TEXT_CHANGE_ELEMENT_KEY);
    let elem = dict
        .object_for_str_key(&elem_key)
        .expect("AXTextChangeElement must be populated");
    assert!(ptr::eq(elem.as_ptr(), platform_node.as_objc_ptr()));

    // Edit dictionary: includes AXTextEditType and changed focus/sync flags.
    let edit_change = TextSelectionChange {
        change_type: TextStateChangeType::Edit,
        direction: TextSelectionDirection::Previous,
        granularity: TextSelectionGranularity::Character,
        edit_type: Some(TextEditType::Delete),
        state_sync: true,
        changed_focus: true,
    };
    let edit_dict = build_text_selection_user_info(&platform_node, edit_change);
    assert_eq!(
        user_info_usize(&edit_dict, AX_TEXT_STATE_CHANGE_TYPE_KEY),
        Some(TextStateChangeType::Edit as usize)
    );
    assert_eq!(
        user_info_usize(&edit_dict, AX_TEXT_SELECTION_DIRECTION_KEY),
        Some(TextSelectionDirection::Previous as usize)
    );
    assert_eq!(
        user_info_usize(&edit_dict, AX_TEXT_SELECTION_GRANULARITY_KEY),
        Some(TextSelectionGranularity::Character as usize)
    );
    assert_eq!(
        user_info_usize(&edit_dict, AX_TEXT_EDIT_TYPE_KEY),
        Some(TextEditType::Delete as usize)
    );
    assert_eq!(
        user_info_bool(&edit_dict, AX_TEXT_STATE_SYNC_KEY),
        Some(true)
    );
    assert_eq!(
        user_info_bool(&edit_dict, AX_TEXT_SELECTION_CHANGED_FOCUS_KEY),
        Some(true)
    );
}

#[test]
fn menu_open_close_hide_and_unhide_post_ax_menu_notifications() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2)]);
    let bar = Node::new(Role::MenuBar);
    let mut group = Node::new(Role::Group);
    group.set_children(vec![]);

    let ctx = make_context(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), bar), (NodeId(2), group)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    // Adding a visible Role::Menu emits AXMenuOpened; Role::MenuBar does not.
    let mut root_open = Node::new(Role::Window);
    root_open.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let mut menu = Node::new(Role::Menu);
    menu.set_label("File");
    let opened = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(0), root_open), (NodeId(3), menu)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(3),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(
        opened.iter().any(|(id, name)| *id == NodeId(3) && name == "AXMenuOpened"),
        "expected AXMenuOpened on NodeId(3), got {opened:?}"
    );
    assert!(!opened.iter().any(|(_, name)| name == "AXMenuClosed"));

    // Updating a visible Role::Menu in place does not re-emit AXMenuOpened or AXMenuClosed.
    let mut menu_renamed = Node::new(Role::Menu);
    menu_renamed.set_label("Edit");
    let renamed = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(3), menu_renamed)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(3),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(!renamed.iter().any(|(_, name)| name == "AXMenuOpened" || name == "AXMenuClosed"));

    // Removing the Role::Menu emits AXMenuClosed BEFORE NodeDestroyed.
    let mut root_closed = Node::new(Role::Window);
    root_closed.set_children(vec![NodeId(1), NodeId(2)]);
    let close_events = collect_events(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(0), root_closed)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let closed_pos = close_events.iter().position(|ev| {
        matches!(
            ev,
            QueuedEvent::Generic {
                node_id,
                notification: super::MacNotificationKind::MenuClosed,
            } if *node_id == NodeId(3)
        )
    });
    let destroyed_pos = close_events
        .iter()
        .position(|ev| matches!(ev, QueuedEvent::NodeDestroyed(id) if *id == NodeId(3)));
    assert!(
        matches!((closed_pos, destroyed_pos), (Some(c), Some(d)) if c < d),
        "AXMenuClosed must precede NodeDestroyed for removed menu"
    );

    // Adding a hidden menu inside Group(2) does not emit AXMenuOpened; unhiding Group(2) does;
    // hiding Group(2) again emits AXMenuClosed before NodeDestroyed.
    let mut group_hidden = Node::new(Role::Group);
    group_hidden.set_hidden();
    group_hidden.set_children(vec![NodeId(4)]);
    let mut nested_menu = Node::new(Role::Menu);
    nested_menu.set_label("Submenu");
    let hidden_add = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(2), group_hidden), (NodeId(4), nested_menu)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(!hidden_add.iter().any(|(_, name)| name == "AXMenuOpened" || name == "AXMenuClosed"));

    let mut group_shown = Node::new(Role::Group);
    group_shown.set_children(vec![NodeId(4)]);
    let unhidden = notifications(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(2), group_shown)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(
        unhidden.iter().any(|(id, name)| *id == NodeId(4) && name == "AXMenuOpened"),
        "expected AXMenuOpened on nested menu when ancestor un-hides, got {unhidden:?}"
    );

    let mut group_rehidden = Node::new(Role::Group);
    group_rehidden.set_hidden();
    group_rehidden.set_children(vec![NodeId(4)]);
    let rehide_events = collect_events(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(2), group_rehidden)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let rehide_closed = rehide_events.iter().position(|ev| {
        matches!(
            ev,
            QueuedEvent::Generic {
                node_id,
                notification: super::MacNotificationKind::MenuClosed,
            } if *node_id == NodeId(4)
        )
    });
    let rehide_destroyed = rehide_events
        .iter()
        .position(|ev| matches!(ev, QueuedEvent::NodeDestroyed(id) if *id == NodeId(4)));
    assert!(
        matches!((rehide_closed, rehide_destroyed), (Some(c), Some(d)) if c < d),
        "AXMenuClosed must precede NodeDestroyed when hiding ancestor of Role::Menu"
    );
}
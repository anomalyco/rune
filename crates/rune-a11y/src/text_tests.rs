use crate::geometry::{Point, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Role, TextDirection, TextPosition as RawPos, TextSelection};
use crate::tree::A11yTree;

fn multiline_tree() -> A11yTree {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);

    let mut input = Node::new(Role::MultilineTextInput);
    input.set_children([NodeId(2), NodeId(3)]);
    input.set_text_direction(TextDirection::LeftToRight);
    input.set_text_selection(TextSelection {
        anchor: RawPos { node: NodeId(2), character_index: 0 },
        focus: RawPos { node: NodeId(3), character_index: 2 },
    });

    let mut run1 = Node::new(Role::TextRun);
    run1.set_value("hi 😀\n");
    run1.set_character_lengths([1, 1, 1, 4, 1]);
    run1.set_word_starts([0, 3]);
    run1.set_bounds(Rect::new(0.0, 0.0, 50.0, 20.0));
    run1.set_character_positions([0.0, 10.0, 20.0, 30.0, 45.0]);
    run1.set_character_widths([10.0, 10.0, 10.0, 15.0, 5.0]);

    let mut run2 = Node::new(Role::TextRun);
    run2.set_value("ok");
    run2.set_character_lengths([1, 1]);
    run2.set_word_starts([0]);
    run2.set_bounds(Rect::new(0.0, 20.0, 20.0, 40.0));
    run2.set_character_positions([0.0, 10.0]);
    run2.set_character_widths([10.0, 10.0]);

    A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), input),
                (NodeId(2), run1),
                (NodeId(3), run2),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    )
}

#[test]
fn text_ranges_map_utf16_usv_lines_words_and_hit_testing() {
    let tree = multiline_tree();
    let input = tree.node_by_id(NodeId(1)).unwrap();
    assert!(input.supports_text_ranges());
    assert_eq!(input.document_range().text(), "hi 😀\nok");
    // "hi 😀\n" = 3 + 2 (surrogate pair) + 1 = 6 UTF-16 units; "ok" = 2 -> total 8 UTF-16, 7 USV.
    assert_eq!(input.document_end().to_global_utf16_index(), 8);
    assert_eq!(input.document_end().to_global_usv_index(), 7);

    let line0 = input.line_range_from_index(0).unwrap();
    assert_eq!(line0.text(), "hi 😀\n");
    let line1 = input.line_range_from_index(1).unwrap();
    assert_eq!(line1.text(), "ok");
    assert!(input.line_range_from_index(2).is_none());

    // Surrogate-pair UTF-16 index 3 and 4 both resolve to character index 3 ("😀")
    let p3 = input.text_position_from_global_utf16_index(3).unwrap();
    let p4 = input.text_position_from_global_utf16_index(4).unwrap();
    assert_eq!(p3.to_raw(), RawPos { node: NodeId(2), character_index: 3 });
    assert_eq!(p4.to_raw(), RawPos { node: NodeId(2), character_index: 3 });

    // Word navigation
    let w1 = input.document_start().forward_to_word_start();
    assert_eq!(w1.to_raw(), RawPos { node: NodeId(2), character_index: 3 });
    assert_eq!(w1.backward_to_word_start(), input.document_start());

    // Selection and bounding boxes
    let sel = input.text_selection().unwrap();
    assert_eq!(sel.text(), "hi 😀\nok");
    let boxes = sel.bounding_boxes();
    assert_eq!(boxes.len(), 2);

    // Hit test into second character of run 2
    let hit = input.text_position_at_point(Point::new(15.0, 25.0));
    assert_eq!(hit.to_raw(), RawPos { node: NodeId(3), character_index: 1 });
}

#[test]
fn password_input_masks_distinct_text_runs() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut pw = Node::new(Role::PasswordInput);
    pw.set_children([NodeId(2)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("secret");
    run.set_character_lengths([1, 1, 1, 1, 1, 1]);
    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), pw), (NodeId(2), run)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let node = tree.node_by_id(NodeId(1)).unwrap();
    assert_eq!(node.value().as_deref(), Some("••••••"));
    assert_eq!(node.document_range().text(), "••••••");
}
#[test]
fn line_range_from_index_preserves_trailing_empty_line_after_newline() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut input = Node::new(Role::MultilineTextInput);
    input.set_children([NodeId(2)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("hi\n");
    run.set_character_lengths([1, 1, 1]);
    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), input), (NodeId(2), run)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let node = tree.node_by_id(NodeId(1)).unwrap();
    assert_eq!(node.line_range_from_index(0).unwrap().text(), "hi\n");
    let trailing = node
        .line_range_from_index(1)
        .expect("trailing empty line after final newline must exist");
    assert!(trailing.is_degenerate());
    assert_eq!(trailing.start(), node.document_end());
    assert!(node.line_range_from_index(2).is_none());
}
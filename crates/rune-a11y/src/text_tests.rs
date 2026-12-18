use core::cmp::Ordering;

use crate::geometry::{Affine, Point, Rect};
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

fn single_run_tree(role: Role, run: Node) -> A11yTree {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut input = Node::new(role);
    input.set_children([NodeId(2)]);
    input.set_text_direction(TextDirection::LeftToRight);
    A11yTree::new(
        TreeUpdate {
            nodes: vec![(NodeId(0), root), (NodeId(1), input), (NodeId(2), run)],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    )
}

#[test]
fn character_metrics_guards_empty_and_truncated_normal_runs() {
    let cases: &[(Vec<f32>, Vec<f32>)] = &[
        (Vec::new(), Vec::new()),
        (vec![0.0, 10.0], vec![10.0, 10.0, 10.0, 10.0]),
        (vec![0.0, 10.0, 20.0, 30.0], vec![10.0]),
    ];
    for (positions, widths) in cases {
        let mut run = Node::new(Role::TextRun);
        run.set_value("abcd");
        run.set_character_lengths([1, 1, 1, 1]);
        run.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0));
        run.set_character_positions(positions.clone());
        run.set_character_widths(widths.clone());

        let tree = single_run_tree(Role::TextInput, run);
        let input = tree.node_by_id(NodeId(1)).unwrap();
        let mut sub = input.document_range();
        sub.set_start(input.text_position_from_global_usv_index(1).unwrap());
        sub.set_end(input.text_position_from_global_usv_index(3).unwrap());
        assert!(sub.bounding_boxes().is_empty());
        assert!(input.document_range().bounding_boxes().is_empty());
        assert_eq!(
            input.text_position_at_point(Point::new(15.0, 10.0)).to_raw(),
            RawPos { node: NodeId(2), character_index: 0 }
        );
    }
}

#[test]
fn character_metrics_guards_password_runs_and_allows_single_glyph_metrics() {
    for (positions, widths) in [
        (Vec::new(), vec![10.0]),
        (vec![0.0], Vec::new()),
    ] {
        let mut run = Node::new(Role::TextRun);
        run.set_value("secret");
        run.set_character_lengths([1, 1, 1, 1, 1, 1]);
        run.set_bounds(Rect::new(0.0, 0.0, 60.0, 20.0));
        run.set_character_positions(positions);
        run.set_character_widths(widths);

        let tree = single_run_tree(Role::PasswordInput, run);
        let input = tree.node_by_id(NodeId(1)).unwrap();
        let mut sub = input.document_range();
        sub.set_start(input.text_position_from_global_usv_index(1).unwrap());
        sub.set_end(input.text_position_from_global_usv_index(3).unwrap());
        assert!(sub.bounding_boxes().is_empty());
        assert_eq!(
            input.text_position_at_point(Point::new(25.0, 10.0)).to_raw(),
            RawPos { node: NodeId(2), character_index: 0 }
        );
    }

    let mut valid_run = Node::new(Role::TextRun);
    valid_run.set_value("secret");
    valid_run.set_character_lengths([1, 1, 1, 1, 1, 1]);
    valid_run.set_bounds(Rect::new(0.0, 0.0, 60.0, 20.0));
    valid_run.set_character_positions([0.0]);
    valid_run.set_character_widths([10.0]);

    let tree = single_run_tree(Role::PasswordInput, valid_run);
    let input = tree.node_by_id(NodeId(1)).unwrap();
    let mut sub = input.document_range();
    sub.set_start(input.text_position_from_global_usv_index(1).unwrap());
    sub.set_end(input.text_position_from_global_usv_index(3).unwrap());
    assert_eq!(sub.bounding_boxes(), vec![Rect::new(10.0, 0.0, 30.0, 20.0)]);
    assert_eq!(
        input.text_position_at_point(Point::new(25.0, 10.0)).to_raw(),
        RawPos { node: NodeId(2), character_index: 2 }
    );
}

#[test]
fn empty_text_run_preserves_bounds_and_overlong_metrics_clamp_to_lengths() {
    let empty_rect = Rect::new(4.0, 8.0, 14.0, 28.0);
    for with_empty_slices in [true, false] {
        let mut empty_run = Node::new(Role::TextRun);
        empty_run.set_value("");
        empty_run.set_character_lengths(Vec::<u8>::new());
        empty_run.set_bounds(empty_rect);
        if with_empty_slices {
            empty_run.set_character_positions(Vec::<f32>::new());
            empty_run.set_character_widths(Vec::<f32>::new());
        }
        let tree = single_run_tree(Role::TextInput, empty_run);
        let input = tree.node_by_id(NodeId(1)).unwrap();
        assert_eq!(input.document_range().bounding_boxes(), vec![empty_rect]);
        assert_eq!(
            input.text_position_at_point(Point::new(8.0, 15.0)).to_raw(),
            RawPos { node: NodeId(2), character_index: 0 }
        );
    }

    // Over-long positions/widths (len 5) for a 2-character run must never return index > 2.
    let mut run = Node::new(Role::TextRun);
    run.set_value("ab");
    run.set_character_lengths([1, 1]);
    run.set_bounds(Rect::new(0.0, 0.0, 50.0, 20.0));
    run.set_character_positions([0.0, 10.0, 20.0, 30.0, 40.0]);
    run.set_character_widths([10.0, 10.0, 10.0, 10.0, 10.0]);
    let tree = single_run_tree(Role::TextInput, run);
    let input = tree.node_by_id(NodeId(1)).unwrap();

    let hit = input.text_position_at_point(Point::new(35.0, 10.0));
    assert_eq!(hit.to_raw(), RawPos { node: NodeId(2), character_index: 2 });

    let mut sub = input.document_range();
    sub.set_start(input.text_position_from_global_usv_index(1).unwrap());
    sub.set_end(hit);
    assert_eq!(sub.text(), "b");
    assert_eq!(sub.bounding_boxes(), vec![Rect::new(10.0, 0.0, 20.0, 20.0)]);
}

fn empty_run() -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value("");
    run.set_character_lengths(Vec::<u8>::new());
    run
}

fn text_run(value: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(value);
    run.set_character_lengths(value.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
    run
}

fn multi_run_tree(runs: Vec<(NodeId, Node)>) -> A11yTree {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut input = Node::new(Role::MultilineTextInput);
    input.set_text_direction(TextDirection::LeftToRight);
    input.set_children(runs.iter().map(|(id, _)| *id).collect::<Vec<_>>());
    let mut nodes = vec![(NodeId(0), root), (NodeId(1), input)];
    nodes.extend(runs);
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    )
}

#[test]
fn empty_leading_middle_and_trailing_text_runs_terminate_navigation_and_compare_equal() {
    let tree = multi_run_tree(vec![
        (NodeId(2), empty_run()),
        (NodeId(3), empty_run()),
        (NodeId(4), text_run("ab\n")),
        (NodeId(5), empty_run()),
        (NodeId(6), empty_run()),
        (NodeId(7), text_run("cd")),
        (NodeId(8), empty_run()),
        (NodeId(9), empty_run()),
    ]);
    let input = tree.node_by_id(NodeId(1)).unwrap();
    let doc_start = input.document_start();
    let doc_end = input.document_end();
    let at_r1_start = input.text_position_from_global_usv_index(0).unwrap();
    let at_r1_end = input
        .text_position_from_global_usv_index(2)
        .unwrap()
        .forward_to_character_end();
    let at_e2 = super::TextPosition {
        root_node: input,
        inner: super::InnerPosition {
            node: tree.node_by_id(NodeId(5)).unwrap(),
            character_index: 0,
        },
    };
    let at_r2_start = input.text_position_from_global_usv_index(3).unwrap();
    let at_r2_end = input
        .text_position_from_global_usv_index(4)
        .unwrap()
        .forward_to_character_end();

    assert!(doc_start.is_document_start());
    assert!(at_r1_start.is_document_start());
    assert_eq!(doc_start.partial_cmp(&at_r1_start), Some(Ordering::Equal));
    assert_eq!(
        doc_start.biased_to_start().to_raw(),
        RawPos { node: NodeId(4), character_index: 0 }
    );
    assert_eq!(
        at_r1_start.biased_to_end().to_raw(),
        RawPos { node: NodeId(2), character_index: 0 }
    );

    assert_eq!(at_r1_end.partial_cmp(&at_e2), Some(Ordering::Equal));
    assert_eq!(at_e2.partial_cmp(&at_r2_start), Some(Ordering::Equal));
    assert_eq!(
        at_e2.biased_to_start().to_raw(),
        RawPos { node: NodeId(7), character_index: 0 }
    );
    assert_eq!(
        at_e2.biased_to_end().to_raw(),
        RawPos { node: NodeId(4), character_index: 3 }
    );

    assert!(at_r2_end.is_document_end());
    assert!(doc_end.is_document_end());
    assert_eq!(at_r2_end.partial_cmp(&doc_end), Some(Ordering::Equal));
    assert_eq!(
        doc_end.biased_to_end().to_raw(),
        RawPos { node: NodeId(7), character_index: 2 }
    );

    assert_eq!(input.document_range().text(), "ab\ncd");
    assert_eq!(doc_start.to_line_index(), 0);
    assert_eq!(at_r1_start.to_line_index(), 0);
    assert_eq!(at_r1_end.to_line_index(), 0);
    assert_eq!(at_r2_start.to_line_index(), 1);
    assert_eq!(at_r2_end.to_line_index(), 1);
    assert_eq!(
        doc_start.forward_to_paragraph_end().to_raw(),
        RawPos { node: NodeId(4), character_index: 3 }
    );
    assert_eq!(
        doc_start.forward_to_paragraph_start().to_raw(),
        RawPos { node: NodeId(7), character_index: 0 }
    );
    assert!(doc_end.forward_to_paragraph_start().is_document_end());
    assert_eq!(
        at_r2_end.backward_to_paragraph_start().to_raw(),
        RawPos { node: NodeId(7), character_index: 0 }
    );
    assert_eq!(
        at_r2_start.backward_to_paragraph_start().to_raw(),
        RawPos { node: NodeId(4), character_index: 0 }
    );
    assert!(at_r1_start.backward_to_paragraph_start().is_document_start());
    assert_eq!(input.line_range_from_index(0).unwrap().text(), "ab\n");
    assert_eq!(input.line_range_from_index(1).unwrap().text(), "cd");
    assert!(input.line_range_from_index(2).is_none());

    let mut pos = doc_start;
    let mut fwd_steps = 0usize;
    while !pos.is_document_end() {
        pos = pos.forward_to_character_start();
        fwd_steps += 1;
        assert!(fwd_steps <= 16);
    }
    assert_eq!(fwd_steps, 5);

    let mut pos = doc_end;
    let mut bwd_steps = 0usize;
    while !pos.is_document_start() {
        pos = pos.backward_to_character_start();
        bwd_steps += 1;
        assert!(bwd_steps <= 16);
    }
    assert_eq!(bwd_steps, 5);

    let all_empty = multi_run_tree(vec![(NodeId(2), empty_run()), (NodeId(3), empty_run())]);
    let empty_input = all_empty.node_by_id(NodeId(1)).unwrap();
    assert!(empty_input.document_start().is_document_end());
    assert!(empty_input.document_end().is_document_start());
    assert_eq!(
        empty_input
            .document_start()
            .partial_cmp(&empty_input.document_end()),
        Some(Ordering::Equal)
    );
    assert!(empty_input.document_range().is_degenerate());
    assert_eq!(empty_input.document_start().to_line_index(), 0);
    assert!(empty_input.document_end().forward_to_paragraph_start().is_document_end());
    assert!(empty_input.document_start().backward_to_paragraph_start().is_document_start());
}

#[test]
fn cyclic_line_links_long_runs_over_255_chars_and_foreign_selections_are_guarded() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(10)]);

    let mut input1 = Node::new(Role::MultilineTextInput);
    input1.set_text_direction(TextDirection::LeftToRight);
    input1.set_children([NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    input1.set_text_selection(TextSelection {
        anchor: RawPos { node: NodeId(2), character_index: 0 },
        focus: RawPos { node: NodeId(11), character_index: 0 },
    });

    let mut input2 = Node::new(Role::MultilineTextInput);
    input2.set_text_direction(TextDirection::LeftToRight);
    input2.set_children([NodeId(11)]);
    input2.set_text_selection(TextSelection {
        anchor: RawPos { node: NodeId(2), character_index: 0 },
        focus: RawPos { node: NodeId(11), character_index: 0 },
    });

    let mut a = text_run("aa");
    a.set_previous_on_line(NodeId(11));
    a.set_next_on_line(NodeId(3));
    let mut b = text_run("bb");
    b.set_previous_on_line(NodeId(4));
    b.set_next_on_line(NodeId(2));
    let mut c = text_run("cc");
    c.set_previous_on_line(NodeId(3));
    c.set_next_on_line(NodeId(11));
    let mut d = text_run("dd");
    d.set_previous_on_line(NodeId(5));
    d.set_next_on_line(NodeId(999));

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), input1),
                (NodeId(2), a),
                (NodeId(3), b),
                (NodeId(4), c),
                (NodeId(5), d),
                (NodeId(10), input2),
                (NodeId(11), text_run("zz")),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );

    let i1 = tree.node_by_id(NodeId(1)).unwrap();
    let i2 = tree.node_by_id(NodeId(10)).unwrap();
    assert!(i1.text_selection().is_none());
    assert!(i1.text_selection_anchor().is_some());
    assert!(i1.text_selection_focus().is_none());
    assert!(i2.text_selection().is_none());
    assert!(i2.text_selection_anchor().is_none());
    assert!(i2.text_selection_focus().is_some());
    assert!(!super::is_text_run_in_root(&tree.node_by_id(NodeId(2)).unwrap(), NodeId(2)));
    assert!(!super::is_text_run_in_root(&i1, NodeId(0)));

    let p_a = i1.text_position_from_global_usv_index(0).unwrap();
    let p_b = i1.text_position_from_global_usv_index(2).unwrap();
    let p_c = i1.text_position_from_global_usv_index(4).unwrap();
    let p_d = i1.text_position_from_global_usv_index(6).unwrap();
    assert_eq!(p_a.to_line_index(), 0);
    assert!(super::is_text_run_in_root(p_a.forward_to_line_end().inner_node(), NodeId(1)));
    assert_eq!(p_c.forward_to_line_end().inner_node().id(), NodeId(4));
    assert_eq!(
        p_d.forward_to_line_end().to_raw(),
        RawPos { node: NodeId(5), character_index: 2 }
    );
    assert!(super::is_text_run_in_root(p_b.backward_to_line_start().inner_node(), NodeId(1)));
    assert!(super::is_text_run_in_root(p_b.forward_to_paragraph_start().inner_node(), NodeId(1)));
    assert!(super::is_text_run_in_root(p_b.forward_to_paragraph_end().inner_node(), NodeId(1)));
    assert!(super::is_text_run_in_root(p_b.backward_to_paragraph_start().inner_node(), NodeId(1)));
    assert!(p_d.to_line_index() <= tree.node_count());

    // Period-2 backward/forward line links also terminate inside the root.
    let mut r2 = text_run("b");
    r2.set_previous_on_line(NodeId(5));
    let mut r3 = text_run("c");
    r3.set_next_on_line(NodeId(2));
    let cyc_tree = multi_run_tree(vec![
        (NodeId(2), text_run("a")),
        (NodeId(3), r2),
        (NodeId(4), r3),
        (NodeId(5), text_run("d")),
    ]);
    let cyc_input = cyc_tree.node_by_id(NodeId(1)).unwrap();
    let cyc_b = cyc_input.text_position_from_global_usv_index(1).unwrap();
    let cyc_d = cyc_input.text_position_from_global_usv_index(3).unwrap();
    assert!(super::is_text_run_in_root(cyc_b.forward_to_paragraph_start().inner_node(), NodeId(1)));
    assert!(super::is_text_run_in_root(cyc_b.forward_to_paragraph_end().inner_node(), NodeId(1)));
    assert!(super::is_text_run_in_root(cyc_d.backward_to_paragraph_start().inner_node(), NodeId(1)));
    assert!(cyc_d.to_line_index() <= cyc_tree.node_count());

    // A WeakRange fails to upgrade after its TextRun moves under another input.
    let mut src_root = Node::new(Role::Window);
    src_root.set_children([NodeId(1), NodeId(10)]);
    let mut src_i1 = Node::new(Role::TextInput);
    src_i1.set_children([NodeId(2)]);
    let mut src_i2 = Node::new(Role::TextInput);
    src_i2.set_children([NodeId(3)]);
    let src_tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), src_root),
                (NodeId(1), src_i1),
                (NodeId(2), text_run("aa")),
                (NodeId(10), src_i2),
                (NodeId(3), text_run("ok")),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let weak = src_tree.node_by_id(NodeId(1)).unwrap().document_range().downgrade();
    let mut dst_root = Node::new(Role::Window);
    dst_root.set_children([NodeId(1), NodeId(10)]);
    let mut dst_i1 = Node::new(Role::TextInput);
    dst_i1.set_children([NodeId(3)]);
    let mut dst_i2 = Node::new(Role::TextInput);
    dst_i2.set_children([NodeId(2)]);
    let moved_tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), dst_root),
                (NodeId(1), dst_i1),
                (NodeId(3), text_run("ok")),
                (NodeId(10), dst_i2),
                (NodeId(2), text_run("aa")),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    assert!(weak.upgrade(&moved_tree).is_none());

    // Runs longer than 255 characters must not wrap u8 word-start indices.
    let mut long_run = Node::new(Role::TextRun);
    long_run.set_value("a".repeat(270));
    long_run.set_character_lengths(vec![1u8; 270]);
    long_run.set_word_starts([0, 10, 200]);
    let mut tail_run = text_run("end");
    tail_run.set_word_starts([0]);
    let long_tree = multi_run_tree(vec![(NodeId(2), long_run), (NodeId(3), tail_run)]);
    let long_input = long_tree.node_by_id(NodeId(1)).unwrap();
    let p200 = long_input.text_position_from_global_usv_index(200).unwrap();
    let p256 = long_input.text_position_from_global_usv_index(256).unwrap();
    let p260 = long_input.text_position_from_global_usv_index(260).unwrap();
    assert!(p200.is_word_start());
    assert_eq!(
        p200.forward_to_word_start().to_raw(),
        RawPos { node: NodeId(3), character_index: 0 }
    );
    for p in [p256, p260] {
        assert!(!p.is_word_start());
        assert_eq!(
            p.forward_to_word_start().to_raw(),
            RawPos { node: NodeId(3), character_index: 0 }
        );
        assert_eq!(
            p.backward_to_word_start().to_raw(),
            RawPos { node: NodeId(2), character_index: 200 }
        );
    }

    // Non-finite points, metrics, bounds, and transforms are guarded.
    let mut bad_run = text_run("abc");
    bad_run.set_bounds(Rect::new(0.0, 0.0, 30.0, 20.0));
    bad_run.set_character_positions([0.0, f32::NAN, 20.0]);
    bad_run.set_character_widths([10.0, 10.0, -5.0]);
    let bad_tree = single_run_tree(Role::TextInput, bad_run);
    let bad_input = bad_tree.node_by_id(NodeId(1)).unwrap();
    assert_eq!(
        bad_input.text_position_at_point(Point::new(f64::NAN, 5.0)),
        bad_input.document_start()
    );
    assert_eq!(
        bad_input.text_position_at_point(Point::new(5.0, f64::INFINITY)),
        bad_input.document_start()
    );
    assert_eq!(
        bad_input.text_position_at_point(Point::new(5.0, 10.0)).to_raw(),
        RawPos { node: NodeId(2), character_index: 0 }
    );
    assert_eq!(
        bad_input.text_position_at_point(Point::new(15.0, 10.0)).to_raw(),
        RawPos { node: NodeId(2), character_index: 3 }
    );
    assert_eq!(
        bad_input.text_position_at_point(Point::new(22.0, 10.0)).to_raw(),
        RawPos { node: NodeId(2), character_index: 3 }
    );
    let bad_node = bad_tree.node_by_id(NodeId(2)).unwrap();
    assert_eq!(
        super::range::character_index_at_point(&bad_node, &bad_input, Point::new(f64::NAN, 0.0)),
        0
    );
    let mut sub = bad_input.document_range();
    sub.set_start(bad_input.text_position_from_global_usv_index(1).unwrap());
    sub.set_end(bad_input.text_position_from_global_usv_index(2).unwrap());
    assert!(sub.bounding_boxes().is_empty());

    for (bounds, transform) in [
        (Rect::new(f64::NAN, 0.0, 20.0, 20.0), Affine::IDENTITY),
        (Rect::new(-f64::MAX, 0.0, f64::MAX, 20.0), Affine::IDENTITY),
        (Rect::new(0.0, 0.0, 20.0, 20.0), Affine::scale(f64::INFINITY)),
    ] {
        let mut run = text_run("ab");
        run.set_bounds(bounds);
        run.set_transform(transform);
        run.set_character_positions([0.0, 10.0]);
        run.set_character_widths([10.0, 10.0]);
        let t = single_run_tree(Role::TextInput, run);
        assert!(t.node_by_id(NodeId(1)).unwrap().document_range().bounding_boxes().is_empty());
    }
}

#[test]
fn nested_editable_roots_cyclic_line_index_and_reversed_degenerate_ranges() {
    // 1. Nested editable controls are isolated from enclosing text roots, while non-editable
    //    structural wrappers (Heading in MultilineTextInput, Label in Document) remain transparent.
    for (outer_role, wrapper_role) in [
        (Role::MultilineTextInput, Role::Heading),
        (Role::Document, Role::Label),
    ] {
        let mut root = Node::new(Role::Window);
        root.set_children([NodeId(1)]);

        let mut outer = Node::new(outer_role);
        outer.set_text_direction(TextDirection::LeftToRight);
        outer.set_children([NodeId(2), NodeId(3), NodeId(10)]);
        outer.set_text_selection(TextSelection {
            anchor: RawPos { node: NodeId(2), character_index: 0 },
            focus: RawPos { node: NodeId(11), character_index: 0 },
        });

        let mut outer_run = text_run("out");
        outer_run.set_next_on_line(NodeId(11));

        let mut wrapper = Node::new(wrapper_role);
        wrapper.set_children([NodeId(4)]);

        let mut inner = Node::new(Role::TextInput);
        inner.set_text_direction(TextDirection::LeftToRight);
        inner.set_children([NodeId(11)]);
        inner.set_text_selection(TextSelection {
            anchor: RawPos { node: NodeId(11), character_index: 0 },
            focus: RawPos { node: NodeId(11), character_index: 2 },
        });

        let mut inner_run = text_run("in");
        inner_run.set_previous_on_line(NodeId(2));

        let tree = A11yTree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), outer),
                    (NodeId(2), outer_run),
                    (NodeId(3), wrapper),
                    (NodeId(4), text_run("hdr")),
                    (NodeId(10), inner),
                    (NodeId(11), inner_run),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
        );

        let outer_ref = tree.node_by_id(NodeId(1)).unwrap();
        let inner_ref = tree.node_by_id(NodeId(10)).unwrap();
        assert!(super::is_text_run_in_root(&tree.node_by_id(NodeId(2)).unwrap(), NodeId(1)));
        assert!(super::is_text_run_in_root(&tree.node_by_id(NodeId(4)).unwrap(), NodeId(1)));
        assert!(!super::is_text_run_in_root(&tree.node_by_id(NodeId(11)).unwrap(), NodeId(1)));
        assert!(super::is_text_run_in_root(&tree.node_by_id(NodeId(11)).unwrap(), NodeId(10)));
        assert_eq!(outer_ref.document_range().text(), "outhdr");
        assert!(outer_ref.text_selection().is_none());
        assert!(outer_ref.text_selection_focus().is_none());
        assert_eq!(inner_ref.text_selection().unwrap().text(), "in");
        assert_eq!(
            outer_ref.document_start().forward_to_line_end().inner_node().id(),
            NodeId(2)
        );
        assert_eq!(
            inner_ref.document_start().backward_to_line_start().inner_node().id(),
            NodeId(11)
        );

        let weak_outer = outer_ref.document_start().to_degenerate_range().downgrade();
        let mut m_root = Node::new(Role::Window);
        m_root.set_children([NodeId(1)]);
        let mut m_outer = Node::new(outer_role);
        m_outer.set_children([NodeId(4), NodeId(10)]);
        let mut m_inner = Node::new(Role::TextInput);
        m_inner.set_children([NodeId(2)]);
        let moved = A11yTree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), m_root),
                    (NodeId(1), m_outer),
                    (NodeId(4), text_run("hdr")),
                    (NodeId(10), m_inner),
                    (NodeId(2), text_run("out")),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
        );
        assert!(weak_outer.upgrade(&moved).is_none());
    }

    // 2. Cyclic line links terminate and return None for line_range_from_index.
    let mut c1 = text_run("a");
    c1.set_previous_on_line(NodeId(4));
    let mut c2 = text_run("b");
    c2.set_previous_on_line(NodeId(5));
    let mut c3 = text_run("c");
    c3.set_next_on_line(NodeId(2));
    let cyc = multi_run_tree(vec![
        (NodeId(2), c1),
        (NodeId(3), c2),
        (NodeId(4), c3),
        (NodeId(5), text_run("d")),
    ]);
    let cyc_input = cyc.node_by_id(NodeId(1)).unwrap();
    assert_eq!(cyc_input.line_range_from_index(0).unwrap().text(), "a");
    assert_eq!(cyc_input.line_range_from_index(1).unwrap().text(), "b");
    assert!(cyc_input.line_range_from_index(2).is_none());
    assert!(cyc_input.line_range_from_index(3).is_none());
    assert!(cyc_input.line_range_from_index(10_000).is_none());
    assert!(cyc_input.line_range_from_index(usize::MAX).is_none());

    let mut adj_b = text_run("b");
    adj_b.set_next_on_line(NodeId(2));
    let adj = multi_run_tree(vec![(NodeId(2), text_run("a")), (NodeId(3), adj_b)]);
    let adj_input = adj.node_by_id(NodeId(1)).unwrap();
    assert_eq!(adj_input.line_range_from_index(0).unwrap().text(), "a");
    assert!(adj_input.line_range_from_index(1).is_none());

    // 3. Reversed equivalent endpoints across an empty run stay degenerate without leaking run2.
    let mut r0 = text_run("a");
    r0.set_bounds(Rect::new(0.0, 0.0, 10.0, 20.0));
    r0.set_character_positions([0.0]);
    r0.set_character_widths([10.0]);
    let r1 = empty_run();
    let mut r2 = text_run("xyz");
    r2.set_bounds(Rect::new(10.0, 0.0, 40.0, 20.0));
    r2.set_character_positions([0.0, 10.0, 20.0]);
    r2.set_character_widths([10.0, 10.0, 10.0]);

    let make_sel_tree = |anchor: RawPos, focus: RawPos| {
        let mut root = Node::new(Role::Window);
        root.set_children([NodeId(1)]);
        let mut input = Node::new(Role::MultilineTextInput);
        input.set_text_direction(TextDirection::LeftToRight);
        input.set_children([NodeId(2), NodeId(3), NodeId(4)]);
        input.set_text_selection(TextSelection { anchor, focus });
        A11yTree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), input),
                    (NodeId(2), r0.clone()),
                    (NodeId(3), r1.clone()),
                    (NodeId(4), r2.clone()),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
        )
    };

    for (anchor, focus) in [
        (RawPos { node: NodeId(4), character_index: 0 }, RawPos { node: NodeId(2), character_index: 1 }),
        (RawPos { node: NodeId(2), character_index: 1 }, RawPos { node: NodeId(4), character_index: 0 }),
        (RawPos { node: NodeId(3), character_index: 0 }, RawPos { node: NodeId(2), character_index: 1 }),
    ] {
        let t = make_sel_tree(anchor, focus);
        let input = t.node_by_id(NodeId(1)).unwrap();
        let sel = input.text_selection().unwrap();
        assert!(sel.is_degenerate());
        assert_eq!(sel.text(), "");
        let boxes = sel.bounding_boxes();
        assert_eq!(boxes, sel.start().to_degenerate_range().bounding_boxes());
        assert!(boxes.iter().all(|r| r.is_empty()));
    }

    let raw_t = make_sel_tree(
        RawPos { node: NodeId(4), character_index: 0 },
        RawPos { node: NodeId(2), character_index: 1 },
    );
    let raw_range = super::TextRange {
        node: raw_t.node_by_id(NodeId(1)).unwrap(),
        start: super::InnerPosition {
            node: raw_t.node_by_id(NodeId(4)).unwrap(),
            character_index: 0,
        },
        end: super::InnerPosition {
            node: raw_t.node_by_id(NodeId(2)).unwrap(),
            character_index: 1,
        },
    };
    assert!(raw_range.is_degenerate());
    assert_eq!(raw_range.text(), "");
    assert_eq!(raw_range.bounding_boxes(), vec![Rect::new(10.0, 0.0, 10.0, 20.0)]);

    let rev_t = make_sel_tree(
        RawPos { node: NodeId(4), character_index: 1 },
        RawPos { node: NodeId(2), character_index: 0 },
    );
    let rev_sel = rev_t.node_by_id(NodeId(1)).unwrap().text_selection().unwrap();
    assert!(!rev_sel.is_degenerate());
    assert_eq!(rev_sel.text(), "ax");
}

#[test]
fn word_starts_filter_unsorted_and_oob_indices_and_clamp_stale_positions() {
    let mut r1 = text_run("ab cd");
    r1.set_word_starts([9, 5, 3, 0, 3]);
    let mut r_empty = empty_run();
    r_empty.set_word_starts([0, 2]);
    let mut r2 = text_run("ef gh");
    r2.set_word_starts([8, 5, 4, 1]);
    let tree = multi_run_tree(vec![(NodeId(2), r1), (NodeId(3), r_empty), (NodeId(4), r2)]);
    let input = tree.node_by_id(NodeId(1)).unwrap();
    let pos = |id, idx| super::TextPosition {
        root_node: input,
        inner: super::InnerPosition {
            node: tree.node_by_id(id).unwrap(),
            character_index: idx,
        },
    };

    assert!(pos(NodeId(2), 0).is_word_start());
    assert!(!pos(NodeId(2), 1).is_word_start());
    assert!(pos(NodeId(2), 3).is_word_start());
    assert!(!pos(NodeId(2), 5).is_word_start());
    assert!(!pos(NodeId(2), 9).is_word_start());
    assert!(!pos(NodeId(3), 0).is_word_start());
    assert!(pos(NodeId(4), 1).is_word_start());
    assert!(pos(NodeId(4), 4).is_word_start());
    assert!(!pos(NodeId(4), 5).is_word_start());

    assert_eq!(pos(NodeId(2), 0).forward_to_word_start().to_raw(), RawPos { node: NodeId(2), character_index: 3 });
    assert_eq!(pos(NodeId(2), 3).forward_to_word_start().to_raw(), RawPos { node: NodeId(4), character_index: 1 });
    assert_eq!(pos(NodeId(4), 1).forward_to_word_start().to_raw(), RawPos { node: NodeId(4), character_index: 4 });
    assert_eq!(pos(NodeId(4), 4).forward_to_word_start(), input.document_end());

    assert_eq!(pos(NodeId(4), 5).backward_to_word_start().to_raw(), RawPos { node: NodeId(4), character_index: 4 });
    assert_eq!(pos(NodeId(4), 4).backward_to_word_start().to_raw(), RawPos { node: NodeId(4), character_index: 1 });
    assert_eq!(pos(NodeId(4), 1).backward_to_word_start().to_raw(), RawPos { node: NodeId(2), character_index: 3 });
    assert_eq!(pos(NodeId(2), 3).backward_to_word_start().to_raw(), RawPos { node: NodeId(2), character_index: 0 });
    assert_eq!(pos(NodeId(2), 50).backward_to_word_start().to_raw(), RawPos { node: NodeId(2), character_index: 3 });

    // Stale/out-of-bounds character_index clamps in global indexing and traverse_text.
    let uni_tree = single_run_tree(Role::TextInput, text_run("ab😀"));
    let uni_in = uni_tree.node_by_id(NodeId(1)).unwrap();
    let uni_run = uni_tree.node_by_id(NodeId(2)).unwrap();
    let oob = super::TextPosition {
        root_node: uni_in,
        inner: super::InnerPosition { node: uni_run, character_index: 99 },
    };
    assert_eq!(oob.to_global_usv_index(), 3);
    assert_eq!(oob.to_global_utf16_index(), 4);
    let partial = super::TextRange {
        node: uni_in,
        start: super::InnerPosition { node: uni_run, character_index: 1 },
        end: super::InnerPosition { node: uni_run, character_index: 99 },
    };
    assert_eq!(partial.text(), "b😀");
    let past_end = super::TextRange {
        node: uni_in,
        start: super::InnerPosition { node: uni_run, character_index: 50 },
        end: super::InnerPosition { node: uni_run, character_index: 99 },
    };
    assert_eq!(past_end.text(), "");

    let pwd_tree = single_run_tree(Role::PasswordInput, text_run("abc"));
    let pwd_in = pwd_tree.node_by_id(NodeId(1)).unwrap();
    let pwd_run = pwd_tree.node_by_id(NodeId(2)).unwrap();
    let pwd_oob = super::TextPosition {
        root_node: pwd_in,
        inner: super::InnerPosition { node: pwd_run, character_index: 99 },
    };
    assert_eq!(pwd_oob.to_global_usv_index(), 3);
    assert_eq!(pwd_oob.to_global_utf16_index(), 3 * crate::tree::PASSWORD_MASKING_CHARACTER.len_utf16());
    let pwd_range = super::TextRange {
        node: pwd_in,
        start: super::InnerPosition { node: pwd_run, character_index: 1 },
        end: super::InnerPosition { node: pwd_run, character_index: 99 },
    };
    assert_eq!(pwd_range.text().chars().count(), 2);

    // Cross-root set_start / set_end are ignored instead of panicking or corrupting the range.
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2)]);
    let mut a = Node::new(Role::TextInput);
    a.set_children([NodeId(3)]);
    let mut b = Node::new(Role::TextInput);
    b.set_children([NodeId(4)]);
    let two = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), a),
                (NodeId(2), b),
                (NodeId(3), text_run("abc")),
                (NodeId(4), text_run("xyz")),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let in_a = two.node_by_id(NodeId(1)).unwrap();
    let in_b = two.node_by_id(NodeId(2)).unwrap();
    let mut range = in_a.document_range();
    let (orig_start, orig_end) = (range.start(), range.end());
    range.set_start(in_b.document_start());
    assert_eq!((range.start(), range.end()), (orig_start, orig_end));
    range.set_end(in_b.document_end());
    assert_eq!((range.start(), range.end()), (orig_start, orig_end));
}

#[test]
fn empty_document_supports_text_ranges_without_leaking_siblings() {
    let mk = |nodes| {
        A11yTree::new(
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(0),
                kind: UpdateKind::Full,
            },
            true,
        )
    };
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);
    let mut doc = Node::new(Role::Document);
    doc.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    doc.set_text_direction(TextDirection::LeftToRight);
    let mut sib = Node::new(Role::Label);
    sib.set_children([NodeId(5)]);
    let tree = mk(vec![
        (NodeId(0), root),
        (NodeId(1), doc),
        (NodeId(2), Node::new(Role::TextInput)),
        (NodeId(3), Node::new(Role::Label)),
        (NodeId(4), sib),
        (NodeId(5), text_run("out")),
    ]);
    let d = tree.node_by_id(NodeId(1)).unwrap();
    assert!(d.supports_text_ranges());
    assert!(!tree.node_by_id(NodeId(2)).unwrap().supports_text_ranges());
    assert!(!tree.node_by_id(NodeId(3)).unwrap().supports_text_ranges());
    let r = d.document_range();
    assert!(r.is_degenerate() && r.text().is_empty() && r.bounding_boxes().is_empty());
    assert!(d.document_start().is_document_start() && d.document_start().is_document_end());
    assert_eq!(d.document_start().forward_to_character_start(), d.document_end());
    assert_eq!(d.document_start().backward_to_character_start(), d.document_start());
    assert_eq!(d.text_position_at_point(Point::new(50.0, 10.0)), d.document_end());
    assert!(d.line_range_from_index(0).unwrap().is_degenerate() && d.line_range_from_index(1).is_none());
    let weak = r.downgrade();
    assert!(weak.upgrade(&tree).is_some());
    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(1)]);
    let mut doc2 = Node::new(Role::Document);
    doc2.set_children([NodeId(6)]);
    let populated = mk(vec![(NodeId(0), root2), (NodeId(1), doc2), (NodeId(6), text_run("hi"))]);
    assert!(weak.upgrade(&populated).is_none());
}
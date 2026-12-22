use crate::geometry::{Affine, Point, Rect};
use crate::long_text::{
    LINE_CLASS, LINES_BOX_CLASS, Text, Unit, bounding_boxes, byte_at_point, drawn_state,
    long_text, long_text_selection, spelling_in_range, spelling_run_at, spelling_spans,
};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Role, TextDirection, TextPosition, TextSelection};
use crate::tree::A11yTree;

#[test]
fn checkpoint_utf16_and_usv_round_trip_beyond_64k() {
    let mut s = String::with_capacity(140_000);
    for i in 0..4_000 {
        s.push_str("line-");
        s.push_str(&i.to_string());
        s.push_str(" 😀 café\n");
    }
    assert!(s.len() > 65_536);
    let text = Text(&s);
    for &byte in &[0usize, 10, 65_536, 70_000, s.len() / 2, s.len()] {
        let clamped = text.clamp(byte);
        let u16_off = text.utf16_with(clamped, 42);
        let usv_off = text.usv_with(clamped, 42);
        assert_eq!(text.from_utf16_with(u16_off, 42), clamped);
        assert_eq!(text.from_usv_with(usv_off, 42), clamped);
        assert_eq!(u16_off, s[..clamped].encode_utf16().count());
        assert_eq!(usv_off, s[..clamped].chars().count());
    }
}

#[test]
fn drawn_lines_spelling_geometry_and_hit_testing() {
    let content = "hello wrld\nnext";
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(content);
    field.set_text_selection(long_text_selection(NodeId(1), 6, 10));
    field.set_children([NodeId(10)]);

    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id("abc:0");
    lbox.set_children([NodeId(11), NodeId(12), NodeId(13)]);

    let mut seg1 = Node::new(Role::GenericContainer);
    seg1.set_class_name(LINE_CLASS);
    seg1.set_author_id("0:6");
    seg1.set_next_on_line(NodeId(12));
    seg1.set_text_direction(TextDirection::LeftToRight);
    seg1.set_bounds(Rect::new(0.0, 0.0, 60.0, 20.0));
    seg1.set_character_lengths([1, 1, 1, 1, 1, 1]);
    seg1.set_character_positions([0.0, 10.0, 20.0, 30.0, 40.0, 50.0]);
    seg1.set_character_widths([10.0; 6]);

    let mut seg2 = Node::new(Role::GenericContainer);
    seg2.set_class_name(LINE_CLASS);
    seg2.set_author_id("6:11");
    seg2.set_previous_on_line(NodeId(11));
    seg2.set_is_spelling_error();
    seg2.set_text_direction(TextDirection::LeftToRight);
    seg2.set_bounds(Rect::new(60.0, 0.0, 110.0, 20.0));
    seg2.set_character_lengths([1, 1, 1, 1, 1]);
    seg2.set_character_positions([0.0, 10.0, 20.0, 30.0, 40.0]);
    seg2.set_character_widths([10.0; 5]);

    let mut line2 = Node::new(Role::GenericContainer);
    line2.set_class_name(LINE_CLASS);
    line2.set_author_id("11:15");
    line2.set_text_direction(TextDirection::LeftToRight);
    line2.set_bounds(Rect::new(0.0, 20.0, 40.0, 40.0));
    line2.set_character_lengths([1, 1, 1, 1]);
    line2.set_character_positions([0.0, 10.0, 20.0, 30.0]);
    line2.set_character_widths([10.0; 4]);

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field),
                (NodeId(10), lbox),
                (NodeId(11), seg1),
                (NodeId(12), seg2),
                (NodeId(13), line2),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );

    let fnode = tree.node_by_id(NodeId(1)).unwrap();
    let (text, _sel) = long_text(&fnode).unwrap();
    let state = drawn_state(&fnode, text);
    assert_eq!(state.content_key, 0xabc);
    assert_eq!(spelling_spans(&state.lines), vec![(6, 11)]);
    assert_eq!(spelling_run_at(&state.lines, text.len(), 7), (6, 11, true));
    assert_eq!(spelling_in_range(&state.lines, text.len(), 0, 6), Some(false));
    assert_eq!(spelling_in_range(&state.lines, text.len(), 6, 10), Some(true));
    assert_eq!(spelling_in_range(&state.lines, text.len(), 4, 8), None);
    assert_eq!(text.line_in(0, &state), Some((0, 11)));
    assert_eq!(text.line_in(1, &state), Some((11, 15)));
    assert_eq!(text.range_at_offset(12, Unit::Line, &state), (11, 15));
    assert_eq!(byte_at_point(&fnode, text, Point::new(75.0, 10.0), true), Some(7));
    assert_eq!(bounding_boxes(&fnode, text, 6, 10).len(), 1);
}
#[test]
fn unkeyed_long_documents_never_alias_cached_checkpoints() {
    let prefix = "0123456789abcdef";
    let suffix = "fedcba9876543210";
    // Two distinct >64 KiB documents with identical byte length and identical 16-byte edges:
    // doc_a is pure ASCII (utf16 == len), doc_b replaces 4-byte ASCII chunks with 4-byte emoji
    // (utf16 == 2 per 4 bytes instead of 4).
    let mut doc_a = String::from(prefix);
    let mut doc_b = String::from(prefix);
    for _ in 0..20_000 {
        doc_a.push_str("abcd");
        doc_b.push('😀');
    }
    doc_a.push_str(suffix);
    doc_b.push_str(suffix);
    assert_eq!(doc_a.len(), doc_b.len());
    assert!(doc_a.len() > 65_536);

    let ta = Text(&doc_a);
    let tb = Text(&doc_b);
    assert_eq!(ta.utf16(doc_a.len()), doc_a.len());
    assert_eq!(tb.utf16(doc_b.len()), prefix.len() + 20_000 * 2 + suffix.len());
    assert_eq!(tb.usv(doc_b.len()), prefix.len() + 20_000 + suffix.len());
}

#[test]
fn line_in_overflow_and_nan_drawn_points_or_metrics_return_cleanly() {
    let mut big = String::from("a\nb\n");
    big.extend(core::iter::repeat_n('x', 70_000));
    big.push_str("\ny");

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(big);
    field.set_text_selection(long_text_selection(NodeId(1), 0, 0));
    field.set_children([NodeId(10)]);
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id("1234:0");
    lbox.set_children([NodeId(11)]);
    let mut line0 = Node::new(Role::GenericContainer);
    line0.set_class_name(LINE_CLASS);
    line0.set_author_id("0:4");
    line0.set_text_direction(TextDirection::LeftToRight);
    line0.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0));

    let big_tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field),
                (NodeId(10), lbox),
                (NodeId(11), line0),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let big_node = big_tree.node_by_id(NodeId(1)).unwrap();
    let (big_text, _) = long_text(&big_node).unwrap();
    let big_state = drawn_state(&big_node, big_text);
    assert_eq!(big_text.line_in(usize::MAX, &big_state), None);
    assert_eq!(big_text.line_in(usize::MAX - 1, &big_state), None);

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("abc\ndef\nghi");
    field.set_text_selection(long_text_selection(NodeId(1), 0, 0));
    field.set_children([NodeId(10)]);
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id("5678:0");
    lbox.set_children([NodeId(11), NodeId(12), NodeId(13)]);

    let mut ln0 = Node::new(Role::GenericContainer);
    ln0.set_class_name(LINE_CLASS);
    ln0.set_author_id("0:4");
    ln0.set_text_direction(TextDirection::LeftToRight);
    ln0.set_bounds(Rect::new(0.0, 0.0, 40.0, 20.0));
    ln0.set_character_lengths([1, 1, 1, 1]);
    ln0.set_character_positions([f32::NAN, 10.0, 20.0, 30.0]);
    ln0.set_character_widths([10.0, f32::INFINITY, 10.0, 10.0]);

    let mut ln1 = Node::new(Role::GenericContainer);
    ln1.set_class_name(LINE_CLASS);
    ln1.set_author_id("4:8");
    ln1.set_text_direction(TextDirection::LeftToRight);
    ln1.set_bounds(Rect::new(f64::NAN, 20.0, 40.0, 40.0));
    ln1.set_character_lengths([1, 1, 1, 1]);
    ln1.set_character_positions([0.0, 10.0, 20.0, 30.0]);
    ln1.set_character_widths([10.0; 4]);

    let mut ln2 = Node::new(Role::GenericContainer);
    ln2.set_class_name(LINE_CLASS);
    ln2.set_author_id("8:11");
    ln2.set_text_direction(TextDirection::LeftToRight);
    ln2.set_bounds(Rect::new(0.0, 40.0, 30.0, 60.0));
    ln2.set_transform(Affine::scale(f64::INFINITY));
    ln2.set_character_lengths([1, 1, 1]);
    ln2.set_character_positions([0.0, 10.0, 20.0]);
    ln2.set_character_widths([10.0; 3]);

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field),
                (NodeId(10), lbox),
                (NodeId(11), ln0),
                (NodeId(12), ln1),
                (NodeId(13), ln2),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let fnode = tree.node_by_id(NodeId(1)).unwrap();
    let (text, _) = long_text(&fnode).unwrap();

    assert_eq!(byte_at_point(&fnode, text, Point::new(f64::NAN, 10.0), true), None);
    assert_eq!(byte_at_point(&fnode, text, Point::new(10.0, f64::INFINITY), true), None);
    assert_eq!(byte_at_point(&fnode, text, Point::new(25.0, 10.0), true), Some(2));

    let is_finite = |r: &Rect| {
        r.x0.is_finite()
            && r.y0.is_finite()
            && r.x1.is_finite()
            && r.y1.is_finite()
            && r.width().is_finite()
            && r.height().is_finite()
    };
    let caret = bounding_boxes(&fnode, text, 0, 0);
    assert_eq!(caret.len(), 1);
    assert!(caret.iter().all(is_finite));
    let nan_span = bounding_boxes(&fnode, text, 0, 1);
    assert_eq!(nan_span.len(), 1);
    assert!(nan_span.iter().all(is_finite));
    assert_eq!(
        bounding_boxes(&fnode, text, 0, 3),
        vec![Rect::new(20.0, 0.0, 30.0, 20.0)]
    );
    assert!(bounding_boxes(&fnode, text, 4, 8).is_empty());
    assert!(bounding_boxes(&fnode, text, 4, 4).is_empty());
    assert!(bounding_boxes(&fnode, text, 8, 11).is_empty());
    assert!(bounding_boxes(&fnode, text, 8, 8).is_empty());
    assert_eq!(
        bounding_boxes(&fnode, text, 0, 11),
        vec![Rect::new(0.0, 0.0, 40.0, 20.0)]
    );
}

#[test]
fn line_in_and_line_of_in_count_partial_gap_lines_consistently() {
    let cases: &[(&str, &[(usize, usize)], &[(usize, usize)])] = &[
        ("abcdef", &[(3, 6)], &[(0, 3), (3, 6)]),
        ("ab\ncdefgh\nij", &[(6, 10), (10, 12)], &[(0, 3), (3, 6), (6, 10), (10, 12)]),
        ("abcdefghi", &[(0, 2), (6, 9)], &[(0, 2), (2, 6), (6, 9)]),
        ("ab\ncd\nef", &[(6, 8)], &[(0, 3), (3, 6), (6, 8)]),
        ("ab\ncdef\nghij", &[(0, 1), (10, 12)], &[(0, 1), (1, 3), (3, 8), (8, 10), (10, 12)]),
    ];
    for &(content, drawn, expected) in cases {
        let mut root = Node::new(Role::Window);
        root.set_children([NodeId(1)]);
        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value(content);
        field.set_text_selection(long_text_selection(NodeId(1), 0, 0));
        field.set_children([NodeId(10)]);
        let mut lbox = Node::new(Role::GenericContainer);
        lbox.set_class_name(LINES_BOX_CLASS);
        lbox.set_author_id("1:0");
        let line_ids: Vec<NodeId> = (0..drawn.len()).map(|k| NodeId(11 + k as u64)).collect();
        lbox.set_children(line_ids.clone());
        let mut nodes = vec![(NodeId(0), root), (NodeId(1), field), (NodeId(10), lbox)];
        for (id, &(a, b)) in line_ids.into_iter().zip(drawn.iter()) {
            let mut ln = Node::new(Role::GenericContainer);
            ln.set_class_name(LINE_CLASS);
            ln.set_author_id(format!("{a}:{b}"));
            nodes.push((id, ln));
        }
        let tree = A11yTree::new(
            TreeUpdate {
                nodes,
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
        );
        let fnode = tree.node_by_id(NodeId(1)).unwrap();
        let (text, _) = long_text(&fnode).unwrap();
        let state = drawn_state(&fnode, text);
        for (n, &span) in expected.iter().enumerate() {
            assert_eq!(text.line_in(n, &state), Some(span), "content={content:?} line={n}");
            for i in span.0..span.1 {
                assert_eq!(text.line_of_in(i, &state), n, "content={content:?} byte={i}");
            }
        }
        assert_eq!(text.line_in(expected.len(), &state), None, "content={content:?}");
        assert_eq!(text.line_of_in(content.len(), &state), expected.len() - 1, "content={content:?}");
    }
}

#[test]
fn format_run_at_splits_language_spelling_and_direction_and_merges_matching_drawn_lines() {
    use super::format_run_at;
    use crate::roles::TextDirection;

    let content = "Hi monde! ok";
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(content);
    field.set_language("en");
    field.set_text_direction(TextDirection::LeftToRight);
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 0 },
        focus: TextPosition { node: NodeId(1), character_index: 0 },
    });
    field.set_children(vec![NodeId(10)]);
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id("7:0");
    lbox.set_children(vec![NodeId(11), NodeId(12), NodeId(13)]);

    let seg = |span: &str| {
        let mut n = Node::new(Role::GenericContainer);
        n.set_class_name(LINE_CLASS);
        n.set_author_id(span);
        n
    };
    let mut s1 = seg("3:5");
    s1.set_language("fr");
    let mut s2 = seg("5:8");
    s2.set_language("fr");
    let mut s3 = seg("8:10");
    s3.set_language("fr");
    s3.set_is_spelling_error();

    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field),
                (NodeId(10), lbox),
                (NodeId(11), s1),
                (NodeId(12), s2),
                (NodeId(13), s3),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let fnode = tree.node_by_id(NodeId(1)).unwrap();
    let (text, _) = long_text(&fnode).unwrap();
    let state = drawn_state(&fnode, text);

    // Adjacent matching "fr" segments merge into (3, 8); gap outside drawn lines inherits default.
    assert_eq!(format_run_at(&state.lines, text.len(), 0, &fnode), (0, 3));
    assert_eq!(format_run_at(&state.lines, text.len(), 4, &fnode), (3, 8));
    assert_eq!(format_run_at(&state.lines, text.len(), 6, &fnode), (3, 8));
    assert_eq!(format_run_at(&state.lines, text.len(), 9, &fnode), (8, 10));
    assert_eq!(format_run_at(&state.lines, text.len(), 11, &fnode), (10, 12));
    assert_eq!(format_run_at(&state.lines, text.len(), 12, &fnode), (10, 12));
}

#[test]
fn virtualized_long_text_page_navigation_crosses_undrawn_gap_without_stalling() {
    use super::{move_page_range, page_next_at, page_prev_at, page_start_at};

    let content = "abcdefghi";
    for upstream in ["0", "1"] {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(1)]);
        let mut field = Node::new(Role::MultilineTextInput);
        field.set_value(content);
        field.set_text_selection(TextSelection {
            anchor: TextPosition { node: NodeId(1), character_index: 2 },
            focus: TextPosition { node: NodeId(1), character_index: 2 },
        });
        field.set_children(vec![NodeId(10)]);
        let mut lbox = Node::new(Role::GenericContainer);
        lbox.set_class_name(LINES_BOX_CLASS);
        lbox.set_author_id(format!("9:{upstream}"));
        lbox.set_children(vec![NodeId(11), NodeId(12)]);
        let mk = |span: &str| {
            let mut n = Node::new(Role::GenericContainer);
            n.set_class_name(LINE_CLASS);
            n.set_author_id(span);
            n
        };
        let tree = A11yTree::new(
            TreeUpdate {
                nodes: vec![
                    (NodeId(0), root),
                    (NodeId(1), field),
                    (NodeId(10), lbox),
                    (NodeId(11), mk("0:2")),
                    (NodeId(12), mk("6:9")),
                ],
                tree: Some(TreeInfo::new(NodeId(0))),
                tree_id: TreeId::ROOT,
                focus: NodeId(1),
                kind: UpdateKind::Full,
            },
            true,
        );
        let fnode = tree.node_by_id(NodeId(1)).unwrap();
        let (text, _) = long_text(&fnode).unwrap();
        let state = drawn_state(&fnode, text);

        assert_eq!(page_next_at(text, &state, 0, 1), 2, "upstream={upstream}");
        assert_eq!(page_next_at(text, &state, 2, 1), 6, "upstream={upstream}: must not stall at 2");
        assert_eq!(page_next_at(text, &state, 6, 1), 9, "upstream={upstream}");
        assert_eq!(page_next_at(text, &state, 9, 1), 9, "upstream={upstream}");
        assert_eq!(page_prev_at(text, &state, 9, 1), 6, "upstream={upstream}");
        assert_eq!(page_prev_at(text, &state, 6, 1), 2, "upstream={upstream}");
        assert_eq!(page_prev_at(text, &state, 2, 1), 0, "upstream={upstream}");
        assert_eq!(page_prev_at(text, &state, 0, 1), 0, "upstream={upstream}");
        if upstream == "0" {
            assert_eq!(page_start_at(text, &state, 2, 1), 2);
            assert_eq!(page_start_at(text, &state, 6, 1), 6);
        }
    }

    // 2 lines/page with visual line starts [0, 2, 4, 8, 10] (gap [4, 8)) and upstream caret at 4:
    // forward from 4 must land on the next page boundary 10 (not line 3 at 8), and backward steps
    // symmetrically 12 -> 10 -> 4 -> 0.
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("abcdefghijkl");
    field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(1), character_index: 4 },
        focus: TextPosition { node: NodeId(1), character_index: 4 },
    });
    field.set_children(vec![NodeId(10)]);
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name(LINES_BOX_CLASS);
    lbox.set_author_id("11:1");
    lbox.set_children(vec![NodeId(11), NodeId(12), NodeId(13), NodeId(14)]);
    let mk = |span: &str| {
        let mut n = Node::new(Role::GenericContainer);
        n.set_class_name(LINE_CLASS);
        n.set_author_id(span);
        n
    };
    let tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root),
                (NodeId(1), field),
                (NodeId(10), lbox),
                (NodeId(11), mk("0:2")),
                (NodeId(12), mk("2:4")),
                (NodeId(13), mk("8:10")),
                (NodeId(14), mk("10:12")),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
    );
    let fnode = tree.node_by_id(NodeId(1)).unwrap();
    let (text, _) = long_text(&fnode).unwrap();
    let state = drawn_state(&fnode, text);

    assert_eq!(page_next_at(text, &state, 0, 2), 4);
    assert_eq!(page_next_at(text, &state, 4, 2), 10);
    assert_eq!(page_next_at(text, &state, 10, 2), 12);
    assert_eq!(page_prev_at(text, &state, 12, 2), 10);
    assert_eq!(page_prev_at(text, &state, 10, 2), 4);
    assert_eq!(page_prev_at(text, &state, 4, 2), 0);

    // Non-degenerate range normalization must use downstream start affinity so repeated
    // Move(Page, 1) advances [0, 4) -> [4, 10) -> [10, 12) even when upstream_caret stays true.
    let mut state = state;
    let (mut s, mut e) = (0usize, 4usize);
    for (count, want_moved, want_range) in [
        (0, 0, (0, 4)),
        (1, 1, (4, 10)),
        (1, 1, (10, 12)),
        (-1, -1, (4, 10)),
        (-1, -1, (0, 4)),
        (-1, 0, (0, 4)),
    ] {
        state.upstream_caret = true;
        let moved = move_page_range(text, &mut state, &mut s, &mut e, 2, count);
        assert_eq!((moved, (s, e)), (want_moved, want_range), "count={count}");
    }
}

fn scalar_checkpoints(s: &str) -> (Vec<(usize, usize, usize, usize)>, usize) {
    let mut marks = vec![(0, 0, 0, 0)];
    let mut usv = 0usize;
    let mut utf16 = 0usize;
    let mut newlines = 0usize;
    let mut next_at = super::CHECKPOINT_STRIDE;
    for (k, ch) in s.char_indices() {
        if k >= next_at {
            marks.push((k, utf16, usv, newlines));
            next_at = k + super::CHECKPOINT_STRIDE;
        }
        usv += 1;
        utf16 += ch.len_utf16();
        if ch == '\n' {
            newlines += 1;
        }
    }
    (marks, usv)
}

#[test]
fn checkpoints_match_scalar_reference_for_ascii_unicode_and_straddling_chars() {
    use super::{CHECKPOINT_STRIDE, count_newlines_between, with_checkpoints_total};

    // Exactly at the stride threshold stays unindexed (single origin mark, `None` total).
    let at_stride = "a".repeat(CHECKPOINT_STRIDE);
    with_checkpoints_total(&at_stride, 0x10_0001, |marks, total| {
        assert_eq!(marks.len(), 1);
        assert_eq!((marks[0].byte, marks[0].utf16, marks[0].usv, marks[0].newlines), (0, 0, 0, 0));
        assert_eq!(total, None);
    });

    let mut cases: Vec<(&str, String)> = vec![
        ("ascii_stride_plus_1", "a".repeat(CHECKPOINT_STRIDE + 1)),
        ("ascii_exact_2x", "a".repeat(2 * CHECKPOINT_STRIDE)),
        ("ascii_newlines_multi_chunk", ("a".repeat(63) + "\n").repeat(3_100)),
        ("ascii_nl_around_boundary", {
            let mut s = "x".repeat(CHECKPOINT_STRIDE - 1);
            s.push_str("\n\n\n");
            s.push_str(&"y".repeat(CHECKPOINT_STRIDE + 17));
            s
        }),
        ("mixed_ascii_unicode_ascii", {
            let mut s = ("p".repeat(127) + "\n").repeat(512);
            s.push_str(&"café 中 😀\n".repeat(6_000));
            s.push_str(&"q".repeat(CHECKPOINT_STRIDE + 25));
            s
        }),
    ];

    // 2-byte ('é'), 3-byte ('中'), and 4-byte surrogate-pair ('😀', 2 UTF-16 code units)
    // characters straddling 64 KiB at every possible lead-byte offset, both at EOF and
    // followed by a second boundary straddle.
    for (label, ch) in [("2b", 'é'), ("3b", '中'), ("4b_surrogate", '😀')] {
        let len = ch.len_utf8();
        for lead in (CHECKPOINT_STRIDE - len + 1)..CHECKPOINT_STRIDE {
            let mut at_eof = "a".repeat(lead);
            at_eof.push(ch);
            cases.push((label, at_eof));

            let mut two_straddles = "a".repeat(lead);
            two_straddles.push(ch);
            two_straddles.push('\n');
            two_straddles.push_str(&"b".repeat(CHECKPOINT_STRIDE - 2));
            two_straddles.push(ch);
            two_straddles.push_str("tail\n");
            cases.push((label, two_straddles));
        }
    }

    for (idx, (label, s)) in cases.iter().enumerate() {
        let key = 0x10_1000 + idx as u64;
        let (want_marks, want_usv) = scalar_checkpoints(s);
        let (got_marks, got_total) = with_checkpoints_total(s, key, |marks, total| {
            let vec: Vec<_> =
                marks.iter().map(|m| (m.byte, m.utf16, m.usv, m.newlines)).collect();
            (vec, total)
        });
        assert_eq!(got_marks, want_marks, "case {idx} ({label}), len={}", s.len());
        assert_eq!(got_total, Some(want_usv), "case {idx} ({label}), total usv");

        let text = Text(s);
        let total_nl = s.bytes().filter(|&b| b == b'\n').count();
        with_checkpoints_total(s, key, |marks, _| {
            assert_eq!(count_newlines_between(s, 0, s.len(), marks), total_nl);
        });
        for probe in [CHECKPOINT_STRIDE - 1, CHECKPOINT_STRIDE, CHECKPOINT_STRIDE + 4, s.len()] {
            let b = text.clamp(probe);
            let u16_off = text.utf16_with(b, key);
            let usv_off = text.usv_with(b, key);
            assert_eq!(text.from_utf16_with(u16_off, key), b, "case {idx} ({label}) probe={probe}");
            assert_eq!(text.checked_from_usv_with(usv_off, key), Some(b));
        }
        assert_eq!(text.checked_from_usv_with(want_usv + 1, key), None);
    }

    rune_core::rest_hooks::run_thread_rest_hooks();
}

#[test]
fn checkpoints_rest_hook_clears_slots_and_skips_active_borrow() {
    use super::{CHECKPOINT_SLOTS, CHECKPOINT_STRIDE, CHECKPOINTS, with_checkpoints_total};

    rune_core::rest_hooks::run_thread_rest_hooks();
    let occupied = || CHECKPOINTS.with(|c| c.borrow().slots.iter().flatten().count());
    assert_eq!(occupied(), 0);

    let payload = "a".repeat(CHECKPOINT_STRIDE + 16);
    for i in 0..CHECKPOINT_SLOTS {
        with_checkpoints_total(&payload, 0x20_0001 + i as u64, |marks, _| {
            assert_eq!(marks.len(), 2);
        });
    }
    assert_eq!(occupied(), CHECKPOINT_SLOTS);

    // An overlapping mutable borrow must skip cleanly instead of panicking.
    CHECKPOINTS.with(|cell| {
        let _guard = cell.borrow_mut();
        rune_core::rest_hooks::run_thread_rest_hooks();
    });
    assert_eq!(occupied(), CHECKPOINT_SLOTS);

    rune_core::rest_hooks::run_thread_rest_hooks();
    assert_eq!(occupied(), 0);
    assert_eq!(CHECKPOINTS.with(|c| c.borrow().next), 0);

    // The one-shot registration survives rest reset and clears subsequent inserts.
    with_checkpoints_total(&payload, 0x20_0099, |marks, _| assert_eq!(marks.len(), 2));
    assert_eq!(occupied(), 1);
    rune_core::rest_hooks::run_thread_rest_hooks();
    assert_eq!(occupied(), 0);
}

use crate::geometry::{Point, Rect};
use crate::long_text::{
    LINE_CLASS, LINES_BOX_CLASS, Text, Unit, bounding_boxes, byte_at_point, drawn_state,
    long_text, long_text_selection, spelling_in_range, spelling_run_at, spelling_spans,
};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Role, TextDirection};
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
//! Cross-platform unit tests for `TextPosition` page stepping (`TextUnit_Page`) and
//! attribute-aware format boundaries (`TextUnit_Format`).

#![forbid(unsafe_code)]

use crate::geometry::Rect;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{ListStyle, Role, TextDirection};
use crate::tree::A11yTree;

use super::{DEFAULT_PAGE_LINES, TextRange, page_lines_from_bounds};

fn mk_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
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
}

fn run(value: &str) -> Node {
    let mut n = Node::new(Role::TextRun);
    n.set_value(value);
    n.set_character_lengths(
        value
            .chars()
            .map(|c| c.len_utf8() as u8)
            .collect::<Vec<_>>(),
    );
    n
}

fn wrap(role: Role, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(role);
    n.set_children(children);
    n
}

fn line_doc(
    count: usize,
    doc_h: Option<f64>,
    line_h: Option<f64>,
    scroll_h: Option<f64>,
) -> A11yTree {
    let mut nodes = Vec::with_capacity(count + 3);
    let mut line_ids = Vec::with_capacity(count);
    for i in 0..count {
        let id = NodeId(10 + i as u64);
        let text = if i + 1 < count {
            format!("L{i:02}\n")
        } else {
            format!("L{i:02}")
        };
        let mut r = run(&text);
        if let Some(h) = line_h {
            r.set_bounds(Rect::new(0.0, i as f64 * h, 100.0, (i + 1) as f64 * h));
        }
        nodes.push((id, r));
        line_ids.push(id);
    }
    let mut doc = wrap(Role::Document, line_ids);
    if let Some(h) = doc_h {
        doc.set_bounds(Rect::new(0.0, 0.0, 100.0, h));
    }
    if let Some(sh) = scroll_h {
        let mut sv = wrap(Role::ScrollView, vec![NodeId(2)]);
        sv.set_bounds(Rect::new(0.0, 0.0, 100.0, sh));
        sv.set_clips_children();
        nodes.push((NodeId(0), wrap(Role::Window, vec![NodeId(1)])));
        nodes.push((NodeId(1), sv));
        nodes.push((NodeId(2), doc));
    } else {
        nodes.push((NodeId(0), wrap(Role::Window, vec![NodeId(2)])));
        nodes.push((NodeId(2), doc));
    }
    mk_tree(nodes)
}

#[test]
fn page_lines_uses_viewport_and_scroll_bounds_clamps_to_one_and_falls_back() {
    let bounded = line_doc(12, Some(100.0), Some(20.0), None);
    assert_eq!(
        page_lines_from_bounds(&bounded.node_by_id(NodeId(2)).unwrap(), Some(20.0)),
        5
    );

    let scrolled = line_doc(12, Some(240.0), Some(20.0), Some(60.0));
    assert_eq!(
        page_lines_from_bounds(&scrolled.node_by_id(NodeId(2)).unwrap(), Some(20.0)),
        3
    );

    let tiny = line_doc(4, Some(10.0), Some(20.0), None);
    assert_eq!(
        page_lines_from_bounds(&tiny.node_by_id(NodeId(2)).unwrap(), Some(20.0)),
        1
    );

    let unbounded = line_doc(4, None, None, None);
    let udoc = unbounded.node_by_id(NodeId(2)).unwrap();
    assert_eq!(page_lines_from_bounds(&udoc, None), DEFAULT_PAGE_LINES);
    assert_eq!(page_lines_from_bounds(&udoc, Some(0.0)), DEFAULT_PAGE_LINES);
    assert_eq!(
        page_lines_from_bounds(&udoc, Some(f64::NAN)),
        DEFAULT_PAGE_LINES
    );
}

#[test]
fn page_navigation_steps_forward_backward_expands_and_clamps_with_and_without_bounds() {
    // 12 lines, viewport 100 / line 20 => 5 lines per page (starts at L00, L05, L10).
    let tree = line_doc(12, Some(100.0), Some(20.0), None);
    let doc = tree.node_by_id(NodeId(2)).unwrap();
    let p0 = doc.document_start();
    assert!(p0.is_page_start());
    assert!(!p0.forward_to_character_start().is_page_start());
    assert_eq!(p0.backward_to_page_start(), p0);

    let p5 = p0.forward_to_page_start();
    assert!(p5.is_page_start());
    assert_eq!(
        TextRange::new(doc, p0.inner, p0.forward_to_page_end().inner).text(),
        "L00\nL01\nL02\nL03\nL04\n"
    );

    let p10 = p5.forward_to_page_start();
    assert!(p10.is_page_start());
    assert_eq!(
        TextRange::new(doc, p5.inner, p5.forward_to_page_end().inner).text(),
        "L05\nL06\nL07\nL08\nL09\n"
    );

    // Chaining forward_to_page_end from page 0 end advances to page 1 end without stalling.
    assert_eq!(
        TextRange::new(
            doc,
            p0.inner,
            p0.forward_to_page_end().forward_to_page_end().inner
        )
        .text(),
        "L00\nL01\nL02\nL03\nL04\nL05\nL06\nL07\nL08\nL09\n",
    );

    let end = p10.forward_to_page_start();
    assert_eq!(end, doc.document_end());
    assert!(!end.is_page_start());
    assert_eq!(end.forward_to_page_start(), doc.document_end());

    // Backward steps: end -> L10 -> L05 -> L00 -> L00; mid-page snaps to page start.
    assert_eq!(end.backward_to_page_start(), p10);
    assert_eq!(p10.backward_to_page_start(), p5);
    assert_eq!(p5.backward_to_page_start(), p0);
    assert_eq!(
        p5.forward_to_line_start()
            .forward_to_character_start()
            .backward_to_page_start(),
        p5
    );

    // Without bounds, falls back to DEFAULT_PAGE_LINES (20) on a 45-line document.
    let fb_tree = line_doc(45, None, None, None);
    let fb_doc = fb_tree.node_by_id(NodeId(2)).unwrap();
    let f0 = fb_doc.document_start();
    let f20 = f0.forward_to_page_start();
    let f40 = f20.forward_to_page_start();
    assert_eq!(f20.inner.node.data().value(), Some("L20\n"));
    assert_eq!(f40.inner.node.data().value(), Some("L40\n"));
    assert_eq!(f40.forward_to_page_start(), fb_doc.document_end());
    assert_eq!(f40.backward_to_page_start(), f20);
    assert_eq!(f20.backward_to_page_start(), f0);

    // Empty document stays clamped safely.
    let empty_tree = mk_tree(vec![
        (NodeId(0), wrap(Role::Window, vec![NodeId(1)])),
        (NodeId(1), Node::new(Role::Document)),
    ]);
    let ed = empty_tree.node_by_id(NodeId(1)).unwrap();
    let es = ed.document_start();
    assert!(es.is_page_start());
    assert_eq!(es.forward_to_page_start(), ed.document_end());
    assert_eq!(es.backward_to_page_start(), ed.document_start());
}

#[test]
fn format_navigation_splits_semantic_language_direction_and_spelling_and_keeps_plain_runs_merged() {
    let mut h1 = wrap(Role::Heading, vec![NodeId(10)]);
    h1.set_level(0);
    let mut h2 = wrap(Role::Heading, vec![NodeId(11)]);
    h2.set_level(1);
    let mut link = wrap(Role::Link, vec![NodeId(14)]);
    link.set_url("https://example.com");
    let mut fr = run("bonjour");
    fr.set_language("fr");
    let mut rtl = run("אב");
    rtl.set_text_direction(TextDirection::RightToLeft);
    let mut err = run("typo");
    err.set_is_spelling_error();
    let mut ol = wrap(Role::List, vec![NodeId(9)]);
    ol.set_list_style(ListStyle::Numeric);

    let mut doc = wrap(
        Role::Document,
        vec![
            NodeId(2),
            NodeId(3),
            NodeId(4),
            NodeId(5),
            NodeId(6),
            NodeId(7),
            NodeId(8),
        ],
    );
    doc.set_language("en");
    doc.set_text_direction(TextDirection::LeftToRight);

    let tree = mk_tree(vec![
        (NodeId(0), wrap(Role::Window, vec![NodeId(1)])),
        (NodeId(1), doc),
        (NodeId(2), h1),
        (NodeId(3), h2),
        // Two consecutive plain runs inside a Label + empty intermediate run stay merged.
        (
            NodeId(4),
            wrap(
                Role::Label,
                vec![NodeId(12), NodeId(20), NodeId(13), NodeId(15), NodeId(16)],
            ),
        ),
        (NodeId(5), wrap(Role::Code, vec![NodeId(17)])),
        (
            NodeId(6),
            wrap(Role::Paragraph, vec![NodeId(18), NodeId(19)]),
        ),
        (NodeId(7), wrap(Role::Blockquote, vec![NodeId(21)])),
        (NodeId(8), ol),
        (NodeId(9), wrap(Role::ListItem, vec![NodeId(22)])),
        (NodeId(10), run("Title")),
        (NodeId(11), run("Sub")),
        (NodeId(12), run("Plain ")),
        (NodeId(20), run("")),
        (NodeId(13), run("text")),
        (NodeId(14), run("docs")),
        (NodeId(15), link),
        (NodeId(16), fr),
        (NodeId(17), run("code")),
        (NodeId(18), rtl),
        (NodeId(19), err),
        (NodeId(21), run("quote")),
        (NodeId(22), run("item")),
    ]);

    let d = tree.node_by_id(NodeId(1)).unwrap();
    let mut cur = d.document_start();
    let mut spans = Vec::new();
    while !cur.is_document_end() {
        assert!(cur.is_format_start());
        let end = cur.forward_to_format_end();
        spans.push(TextRange::new(d, cur.inner, end.inner).text());
        let next = cur.forward_to_format_start();
        assert_ne!(next, cur);
        cur = next;
    }
    assert_eq!(
        spans,
        [
            "Title",
            "Sub",
            "Plain text",
            "docs",
            "bonjour",
            "code",
            "אב",
            "typo",
            "quote",
            "item"
        ]
    );

    // Chaining forward_to_format_end from H1 end advances to H2 end without stalling.
    let e1 = d.document_start().forward_to_format_end();
    let e2 = e1.forward_to_format_end();
    assert_eq!(
        TextRange::new(d, d.document_start().inner, e2.inner).text(),
        "TitleSub"
    );

    // Walking backward returns the exact same format starts in reverse order.
    let mut back = Vec::new();
    let mut bcur = d.document_end();
    while !bcur.is_document_start() {
        bcur = bcur.backward_to_format_start();
        back.push(TextRange::new(d, bcur.inner, bcur.forward_to_format_end().inner).text());
    }
    back.reverse();
    assert_eq!(back, spans);
}

#[test]
fn mixed_line_heights_keep_stable_round_trip_page_boundaries() {
    // 100 px viewport; L00..L04 and L06..L11 are 20 px, L05 is 30 px.
    let mut nodes = Vec::new();
    let mut ids = Vec::new();
    let mut y = 0.0;
    for i in 0..12usize {
        let id = NodeId(10 + i as u64);
        let h = if i == 5 { 30.0 } else { 20.0 };
        let mut r = run(&if i + 1 < 12 {
            format!("L{i:02}\n")
        } else {
            format!("L{i:02}")
        });
        r.set_bounds(Rect::new(0.0, y, 100.0, y + h));
        y += h;
        nodes.push((id, r));
        ids.push(id);
    }
    let mut doc = wrap(Role::Document, ids);
    doc.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    nodes.push((NodeId(0), wrap(Role::Window, vec![NodeId(1)])));
    nodes.push((NodeId(1), doc));
    let tree = mk_tree(nodes);
    let d = tree.node_by_id(NodeId(1)).unwrap();

    let p0 = d.document_start();
    let p1 = p0.forward_to_page_start();
    assert_eq!(p1.inner.node.data().value(), Some("L05\n"));
    assert!(p1.is_page_start());
    assert_eq!(
        p1.backward_to_page_start(),
        p0,
        "backward from 30px L05 must return to L00"
    );
    let p2 = p1.forward_to_page_start();
    assert_eq!(p2.inner.node.data().value(), Some("L10\n"));
    assert!(p2.is_page_start());
    assert_eq!(p2.backward_to_page_start(), p1);
    assert_eq!(p2.forward_to_page_start(), d.document_end());
    assert_eq!(d.document_end().backward_to_page_start(), p2);
}

#[test]
fn inverted_raw_bounds_fall_back_to_default_page_lines() {
    use crate::geometry::Affine;

    // Raw inverted container height (y0=100, y1=0) even under identity or negative-Y transform.
    let mut r0 = run("a\n");
    r0.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    let mut doc_inv_h = wrap(Role::Document, vec![NodeId(10)]);
    doc_inv_h.set_bounds(Rect::new(0.0, 100.0, 100.0, 0.0));
    doc_inv_h.set_transform(Affine::IDENTITY);
    let t_h = mk_tree(vec![
        (NodeId(0), wrap(Role::Window, vec![NodeId(1)])),
        (NodeId(1), doc_inv_h),
        (NodeId(10), r0),
    ]);
    assert_eq!(
        page_lines_from_bounds(&t_h.node_by_id(NodeId(1)).unwrap(), Some(20.0)),
        DEFAULT_PAGE_LINES,
    );

    // Raw inverted width (x0=100, x1=0) on line run falls back to DEFAULT_PAGE_LINES.
    let mut r_inv = run("a\n");
    r_inv.set_bounds(Rect::new(100.0, 0.0, 0.0, 20.0));
    let mut doc_ok = wrap(Role::Document, vec![NodeId(10)]);
    doc_ok.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    let t_w = mk_tree(vec![
        (NodeId(0), wrap(Role::Window, vec![NodeId(1)])),
        (NodeId(1), doc_ok),
        (NodeId(10), r_inv),
    ]);
    assert_eq!(
        super::positive_finite_height(&t_w.node_by_id(NodeId(10)).unwrap()),
        None,
    );
}

#[test]
fn format_identity_distinguishes_link_none_vs_empty_and_heading_level_around_code() {
    let link_none = wrap(Role::Link, vec![NodeId(10)]);
    let mut link_empty = wrap(Role::Link, vec![NodeId(11)]);
    link_empty.set_url("");
    let mut link_url = wrap(Role::Link, vec![NodeId(12)]);
    link_url.set_url("https://example.com");

    let mut h1 = wrap(Role::Heading, vec![NodeId(20)]);
    h1.set_level(0);
    let mut h2 = wrap(Role::Heading, vec![NodeId(21)]);
    h2.set_level(1);

    let tree = mk_tree(vec![
        (NodeId(0), wrap(Role::Window, vec![NodeId(1)])),
        (
            NodeId(1),
            wrap(
                Role::Document,
                vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)],
            ),
        ),
        (NodeId(2), link_none),
        (NodeId(3), link_empty),
        (NodeId(4), link_url),
        (NodeId(5), h1),
        (NodeId(6), h2),
        (NodeId(20), wrap(Role::Code, vec![NodeId(13)])),
        (NodeId(21), wrap(Role::Code, vec![NodeId(14)])),
        (NodeId(10), run("none")),
        (NodeId(11), run("empty")),
        (NodeId(12), run("url")),
        (NodeId(13), run("c1")),
        (NodeId(14), run("c2")),
    ]);

    let d = tree.node_by_id(NodeId(1)).unwrap();
    let mut cur = d.document_start();
    let mut spans = Vec::new();
    while !cur.is_document_end() {
        spans.push(TextRange::new(d, cur.inner, cur.forward_to_format_end().inner).text());
        cur = cur.forward_to_format_start();
    }
    assert_eq!(spans, ["none", "empty", "url", "c1", "c2"]);
}

#[test]
fn page_navigation_scales_linearly_and_invalidates_on_update() {
    const LINES: usize = 2_000;
    let mut tree = line_doc(LINES, Some(200.0), Some(20.0), None);
    let doc = tree.node_by_id(NodeId(2)).unwrap();

    super::page::reset_backward_steps();
    let mut cur = doc.document_start();
    let mut forward_pages = 0usize;
    while !cur.is_document_end() {
        assert!(cur.is_page_start());
        let next = cur.forward_to_page_start();
        assert_ne!(next, cur);
        cur = next;
        forward_pages += 1;
    }
    assert_eq!(forward_pages, LINES / 10);

    let mut backward_pages = 0usize;
    while !cur.is_document_start() {
        let prev = cur.backward_to_page_start();
        assert_ne!(prev, cur);
        cur = prev;
        assert!(cur.is_page_start());
        backward_pages += 1;
    }
    assert_eq!(backward_pages, LINES / 10);

    let steps = super::page::backward_steps();
    assert!(
        steps <= LINES * 2,
        "expected linear backward line-index steps across {LINES} lines, got {steps}"
    );

    // Shrinking the document viewport height from 200 to 100 invalidates cached page size (10 -> 5).
    let mut updated_doc = wrap(
        Role::Document,
        (0..LINES).map(|i| NodeId(10 + i as u64)).collect(),
    );
    updated_doc.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(2), updated_doc)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        &mut crate::tree::NoopChangeHandler,
    );
    let doc = tree.node_by_id(NodeId(2)).unwrap();
    let first_page = doc.document_start().forward_to_page_start();
    assert_eq!(first_page.inner.node.id(), NodeId(15));
    assert!(first_page.is_page_start());
}

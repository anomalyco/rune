use crate::filter::{FilterResult, common_filter, is_clipped_by_scroll_parent};
use crate::{
    A11yTree, Affine, Node, NodeId, Point, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

fn make_tree(root: NodeId, nodes: Vec<(NodeId, Node)>) -> A11yTree {
    A11yTree::new(
        TreeUpdate {
            nodes,
            tree: Some(TreeInfo::new(root)),
            tree_id: TreeId::ROOT,
            focus: root,
            kind: UpdateKind::Full,
        },
        false,
    )
}

fn bounded(role: Role, y0: f64, y1: f64) -> Node {
    let mut n = Node::new(role);
    n.set_bounds(Rect::new(0.0, y0, 100.0, y1));
    n
}

fn five_rows(base: u64, role: Role) -> (Vec<NodeId>, Vec<(NodeId, Node)>) {
    let ids: Vec<NodeId> = (0..5).map(|i| NodeId(base + i)).collect();
    let ys = [
        (-40.0, -20.0),
        (-20.0, 0.0),
        (0.0, 20.0),
        (20.0, 40.0),
        (40.0, 60.0),
    ];
    let nodes = ids
        .iter()
        .zip(ys)
        .map(|(&id, (y0, y1))| (id, bounded(role, y0, y1)))
        .collect();
    (ids, nodes)
}

#[test]
fn common_filter_keeps_distant_clipped_rows_only_inside_document_subtrees() {
    let mut nodes = Vec::new();

    // 1. Direct clipping Role::Document keeps all five rows.
    let (doc_ids, doc_rows) = five_rows(10, Role::Paragraph);
    let mut doc = bounded(Role::Document, 0.0, 20.0);
    doc.set_clips_children();
    doc.set_children(doc_ids.clone());
    nodes.push((NodeId(1), doc));
    nodes.extend(doc_rows);

    // 2. Role::Document wrapping a clipping Role::ScrollView keeps all five rows.
    let (nested_ids, nested_rows) = five_rows(20, Role::Paragraph);
    let mut nested_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    nested_scroll.set_clips_children();
    nested_scroll.set_children(nested_ids.clone());
    let mut outer_doc = bounded(Role::Document, 0.0, 20.0);
    outer_doc.set_children([NodeId(3)]);
    nodes.push((NodeId(2), outer_doc));
    nodes.push((NodeId(3), nested_scroll));
    nodes.extend(nested_rows);

    // 3. Clipping Role::RootWebArea keeps all five rows.
    let (web_ids, web_rows) = five_rows(30, Role::Paragraph);
    let mut web = bounded(Role::RootWebArea, 0.0, 20.0);
    web.set_clips_children();
    web.set_children(web_ids.clone());
    nodes.push((NodeId(4), web));
    nodes.extend(web_rows);

    // 4. Role::Document -> Role::Terminal -> clipping ScrollView keeps the 1-item buffer.
    let (term_ids, term_rows) = five_rows(40, Role::Paragraph);
    let mut term_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    term_scroll.set_clips_children();
    term_scroll.set_children(term_ids.clone());
    let mut term = bounded(Role::Terminal, 0.0, 20.0);
    term.set_children([NodeId(7)]);
    let mut term_doc = bounded(Role::Document, 0.0, 20.0);
    term_doc.set_children([NodeId(6)]);
    nodes.push((NodeId(5), term_doc));
    nodes.push((NodeId(6), term));
    nodes.push((NodeId(7), term_scroll));
    nodes.extend(term_rows);

    // 5. Plain clipping ScrollView containing Role::Document cards keeps the 1-item buffer.
    let (card_ids, card_rows) = five_rows(50, Role::Document);
    let mut plain_scroll = bounded(Role::ScrollView, 0.0, 20.0);
    plain_scroll.set_clips_children();
    plain_scroll.set_children(card_ids.clone());
    nodes.push((NodeId(8), plain_scroll));
    nodes.extend(card_rows);

    // 6. Hidden rows and rows inside hidden wrappers stay excluded inside Role::Document.
    let mut hidden_row = bounded(Role::Paragraph, -80.0, -60.0);
    hidden_row.set_hidden();
    let mut hidden_wrap = Node::new(Role::GenericContainer);
    hidden_wrap.set_hidden();
    hidden_wrap.set_children([NodeId(62)]);
    let hidden_child = bounded(Role::Paragraph, 80.0, 100.0);
    let mut wrap_vis = Node::new(Role::GenericContainer);
    wrap_vis.set_children([NodeId(63)]);
    let wrapped_offscreen = bounded(Role::Paragraph, 120.0, 140.0);
    let mut doc_hidden = bounded(Role::Document, 0.0, 20.0);
    doc_hidden.set_clips_children();
    doc_hidden.set_children([NodeId(60), NodeId(61), NodeId(64)]);
    nodes.extend([
        (NodeId(9), doc_hidden),
        (NodeId(60), hidden_row),
        (NodeId(61), hidden_wrap),
        (NodeId(62), hidden_child),
        (NodeId(63), wrapped_offscreen),
        (NodeId(64), wrap_vis),
    ]);

    let mut root = Node::new(Role::Window);
    root.set_children([
        NodeId(1),
        NodeId(2),
        NodeId(4),
        NodeId(5),
        NodeId(8),
        NodeId(9),
    ]);
    nodes.push((NodeId(0), root));

    let tree = make_tree(NodeId(0), nodes);
    for id in doc_ids.iter().chain(&nested_ids).chain(&web_ids) {
        assert_eq!(
            common_filter(&tree.node_by_id(*id).unwrap()),
            FilterResult::Include,
            "{id:?}"
        );
    }
    // `is_clipped_by_scroll_parent` itself remains unchanged (used directly by Android).
    assert!(is_clipped_by_scroll_parent(
        &tree.node_by_id(NodeId(10)).unwrap(),
        &|_| FilterResult::Include
    ));
    assert!(is_clipped_by_scroll_parent(
        &tree.node_by_id(NodeId(14)).unwrap(),
        &|_| FilterResult::Include
    ));

    let expected_buf = [
        FilterResult::ExcludeSubtree,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::ExcludeSubtree,
    ];
    for (&id, want) in term_ids.iter().zip(expected_buf) {
        assert_eq!(
            common_filter(&tree.node_by_id(id).unwrap()),
            want,
            "term {id:?}"
        );
    }
    for (&id, want) in card_ids.iter().zip(expected_buf) {
        assert_eq!(
            common_filter(&tree.node_by_id(id).unwrap()),
            want,
            "card {id:?}"
        );
    }
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(60)).unwrap()),
        FilterResult::ExcludeSubtree
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(62)).unwrap()),
        FilterResult::ExcludeSubtree
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(63)).unwrap()),
        FilterResult::Include
    );
}

#[test]
fn hit_test_ignores_clipped_offscreen_document_rows_overlapping_earlier_sibling() {
    let mut root = bounded(Role::Window, 0.0, 200.0);
    root.set_children([NodeId(1), NodeId(2)]);
    let header = bounded(Role::Button, 0.0, 40.0);

    // Viewport is y=40..100 in window space; scrolled by -200, local viewport is y=240..300.
    // Row 0 sits at local y=200..220 (window y=0..20), overlapping `header` while clipped out.
    let mut doc = bounded(Role::Document, 240.0, 300.0);
    doc.set_clips_children();
    doc.set_transform(Affine::translate((0.0, -200.0)));
    doc.set_children([NodeId(3), NodeId(4)]);
    let row_clipped = bounded(Role::Button, 200.0, 220.0);
    let row_visible = bounded(Role::Button, 240.0, 260.0);

    let tree = make_tree(
        NodeId(0),
        vec![
            (NodeId(0), root),
            (NodeId(1), header),
            (NodeId(2), doc),
            (NodeId(3), row_clipped),
            (NodeId(4), row_visible),
        ],
    );
    assert_eq!(
        common_filter(&tree.node_by_id(NodeId(3)).unwrap()),
        FilterResult::Include
    );
    assert_eq!(
        tree.root()
            .node_at_point(Point::new(10.0, 10.0), &common_filter)
            .map(|n| n.id()),
        Some(NodeId(1)),
    );
    assert_eq!(
        tree.root()
            .node_at_point(Point::new(10.0, 50.0), &common_filter)
            .map(|n| n.id()),
        Some(NodeId(4)),
    );
}

#[test]
fn common_filter_excludes_distant_terminal_directly_inside_document() {
    let make_doc_with_terminals = |role: Role, base: u64| -> Vec<(NodeId, Node)> {
        let mut t_top = bounded(Role::Terminal, -40.0, -20.0);
        t_top.set_children([NodeId(base + 10)]);
        let t_top_child = bounded(Role::Label, -40.0, -20.0);
        let t_prev = bounded(Role::Terminal, -20.0, 0.0);
        let visible = bounded(Role::Paragraph, 0.0, 20.0);
        let t_next = bounded(Role::Terminal, 20.0, 40.0);
        let mut t_bot = bounded(Role::Terminal, 40.0, 60.0);
        t_bot.set_children([NodeId(base + 11)]);
        let t_bot_child = bounded(Role::Label, 40.0, 60.0);
        let mut wrap = Node::new(Role::GenericContainer);
        wrap.set_children([NodeId(base + 12)]);
        let t_wrapped = bounded(Role::Terminal, 80.0, 100.0);

        let mut doc = bounded(role, 0.0, 20.0);
        doc.set_clips_children();
        doc.set_children([
            NodeId(base + 1),
            NodeId(base + 2),
            NodeId(base + 3),
            NodeId(base + 4),
            NodeId(base + 5),
            NodeId(base + 6),
        ]);
        vec![
            (NodeId(base), doc),
            (NodeId(base + 1), t_top),
            (NodeId(base + 2), t_prev),
            (NodeId(base + 3), visible),
            (NodeId(base + 4), t_next),
            (NodeId(base + 5), t_bot),
            (NodeId(base + 6), wrap),
            (NodeId(base + 10), t_top_child),
            (NodeId(base + 11), t_bot_child),
            (NodeId(base + 12), t_wrapped),
        ]
    };

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(100), NodeId(200)]);
    let mut nodes = vec![(NodeId(0), root)];
    nodes.extend(make_doc_with_terminals(Role::Document, 100));
    nodes.extend(make_doc_with_terminals(Role::RootWebArea, 200));

    let tree = make_tree(NodeId(0), nodes);
    for base in [100, 200] {
        for off in [1, 5, 10, 11, 12] {
            assert_eq!(
                common_filter(&tree.node_by_id(NodeId(base + off)).unwrap()),
                FilterResult::ExcludeSubtree,
                "node {} must be culled",
                base + off
            );
        }
        for off in [2, 3, 4] {
            assert_eq!(
                common_filter(&tree.node_by_id(NodeId(base + off)).unwrap()),
                FilterResult::Include,
                "node {} must stay included",
                base + off
            );
        }
    }
}

#[test]
fn common_filter_clips_inner_scroll_views_inside_root_web_area_unless_in_document_or_feed() {
    let mut nodes = Vec::new();
    let expected_buf = [
        FilterResult::ExcludeSubtree,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::Include,
        FilterResult::ExcludeSubtree,
    ];

    // Inner clipping ScrollView directly inside RootWebArea keeps the 1-item buffer.
    let (sv_ids, sv_rows) = five_rows(10, Role::Paragraph);
    let mut sv = bounded(Role::ScrollView, 0.0, 20.0);
    sv.set_clips_children();
    sv.set_children(sv_ids.clone());
    nodes.push((NodeId(2), sv));
    nodes.extend(sv_rows);

    // Document -> clipping ScrollView inside RootWebArea keeps all five rows.
    let (doc_ids, doc_rows) = five_rows(20, Role::Paragraph);
    let mut doc_sv = bounded(Role::ScrollView, 0.0, 20.0);
    doc_sv.set_clips_children();
    doc_sv.set_children(doc_ids.clone());
    let mut doc = bounded(Role::Document, 0.0, 20.0);
    doc.set_children([NodeId(4)]);
    nodes.extend([(NodeId(3), doc), (NodeId(4), doc_sv)]);
    nodes.extend(doc_rows);

    // Feed -> clipping ScrollView inside RootWebArea keeps all five rows.
    let (feed_sv_ids, feed_sv_rows) = five_rows(30, Role::Article);
    let mut feed_sv = bounded(Role::ScrollView, 0.0, 20.0);
    feed_sv.set_clips_children();
    feed_sv.set_children(feed_sv_ids.clone());
    let mut feed = bounded(Role::Feed, 0.0, 20.0);
    feed.set_children([NodeId(6)]);
    nodes.extend([(NodeId(5), feed), (NodeId(6), feed_sv)]);
    nodes.extend(feed_sv_rows);

    // Direct clipping Feed inside RootWebArea keeps all five rows.
    let (feed_ids, feed_rows) = five_rows(40, Role::Article);
    let mut direct_feed = bounded(Role::Feed, 0.0, 20.0);
    direct_feed.set_clips_children();
    direct_feed.set_children(feed_ids.clone());
    nodes.push((NodeId(7), direct_feed));
    nodes.extend(feed_rows);

    // Feed -> Terminal -> clipping ScrollView still keeps the 1-item buffer.
    let (term_ids, term_rows) = five_rows(50, Role::Paragraph);
    let mut term_sv = bounded(Role::ScrollView, 0.0, 20.0);
    term_sv.set_clips_children();
    term_sv.set_children(term_ids.clone());
    let mut term = bounded(Role::Terminal, 0.0, 20.0);
    term.set_children([NodeId(100)]);
    let mut term_feed = bounded(Role::Feed, 0.0, 20.0);
    term_feed.set_children([NodeId(9)]);
    nodes.extend([(NodeId(8), term_feed), (NodeId(9), term), (NodeId(100), term_sv)]);
    nodes.extend(term_rows);

    let mut web = bounded(Role::RootWebArea, 0.0, 200.0);
    web.set_children([NodeId(2), NodeId(3), NodeId(5), NodeId(7), NodeId(8)]);
    nodes.push((NodeId(1), web));

    // Direct clipping RootWebArea through GenericContainer keeps off-screen row included.
    let mut wrap = Node::new(Role::GenericContainer);
    wrap.set_children([NodeId(202)]);
    let mut clip_web = bounded(Role::RootWebArea, 0.0, 20.0);
    clip_web.set_clips_children();
    clip_web.set_children([NodeId(201)]);
    nodes.extend([
        (NodeId(200), clip_web),
        (NodeId(201), wrap),
        (NodeId(202), bounded(Role::Paragraph, 120.0, 140.0)),
    ]);

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(200)]);
    nodes.push((NodeId(0), root));

    let tree = make_tree(NodeId(0), nodes);
    for (&id, want) in sv_ids.iter().zip(expected_buf) {
        assert_eq!(common_filter(&tree.node_by_id(id).unwrap()), want, "sv {id:?}");
    }
    for (&id, want) in term_ids.iter().zip(expected_buf) {
        assert_eq!(common_filter(&tree.node_by_id(id).unwrap()), want, "term {id:?}");
    }
    for id in doc_ids.iter().chain(&feed_sv_ids).chain(&feed_ids) {
        assert_eq!(common_filter(&tree.node_by_id(*id).unwrap()), FilterResult::Include, "{id:?}");
    }
    assert_eq!(common_filter(&tree.node_by_id(NodeId(202)).unwrap()), FilterResult::Include);
}

#[test]
fn visible_utf16_range_clips_runs_surrogates_and_long_text_drawn_lines() {
    use crate::{TextPosition, TextSelection};

    let make_run = |text: &str, bounds: Option<Rect>| {
        let mut r = Node::new(Role::TextRun);
        r.set_value(text);
        r.set_character_lengths(text.chars().map(|c| c.len_utf8() as u8).collect::<Vec<_>>());
        if let Some(b) = bounds {
            r.set_bounds(b);
        }
        r
    };

    // Single-line field matching the macOS reproducer: visible range spans all 10 UTF-16 units.
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1), NodeId(10), NodeId(20), NodeId(30)]);

    let mut field = Node::new(Role::TextInput);
    field.set_bounds(Rect::new(10.0, 10.0, 200.0, 40.0));
    field.set_value("some words");
    field.set_children(vec![NodeId(2)]);

    // Clipped multiline field with offscreen first/last lines, emoji surrogate pair, and omitted-bounds run.
    let mut sv = Node::new(Role::ScrollView);
    sv.set_bounds(Rect::new(0.0, 50.0, 200.0, 90.0));
    sv.set_clips_children();
    sv.set_children(vec![NodeId(11)]);
    let mut multi = Node::new(Role::MultilineTextInput);
    multi.set_bounds(Rect::new(0.0, 30.0, 200.0, 130.0));
    multi.set_children(vec![NodeId(12), NodeId(13), NodeId(14), NodeId(15), NodeId(16)]);

    // Long-text field (>64 KiB model using `\x1frune-lines`) with partial visibility and emoji.
    let long_val = "aa\n😀bb\ncc\ndd";
    let mut long_field = Node::new(Role::MultilineTextInput);
    long_field.set_bounds(Rect::new(0.0, 100.0, 200.0, 140.0));
    long_field.set_value(long_val);
    long_field.set_text_selection(TextSelection {
        anchor: TextPosition { node: NodeId(20), character_index: 0 },
        focus: TextPosition { node: NodeId(20), character_index: 0 },
    });
    long_field.set_children(vec![NodeId(21)]);
    let mut lbox = Node::new(Role::GenericContainer);
    lbox.set_class_name("\x1frune-lines");
    lbox.set_author_id("0:0");
    lbox.set_bounds(Rect::new(0.0, 100.0, 200.0, 140.0));
    lbox.set_children(vec![NodeId(22), NodeId(23), NodeId(24), NodeId(25)]);
    let make_line = |span: &str, bounds: Option<Rect>| {
        let mut n = Node::new(Role::GenericContainer);
        n.set_class_name("\x1frune-line");
        n.set_author_id(span);
        if let Some(b) = bounds {
            n.set_bounds(b);
        }
        n
    };

    // Hidden text field must report (0, 0).
    let mut hidden_field = Node::new(Role::TextInput);
    hidden_field.set_bounds(Rect::new(10.0, 200.0, 100.0, 220.0));
    hidden_field.set_hidden();
    hidden_field.set_children(vec![NodeId(31)]);

    let tree = make_tree(
        NodeId(0),
        vec![
            (NodeId(0), root),
            (NodeId(1), field),
            (NodeId(2), make_run("some words", Some(Rect::new(10.0, 10.0, 200.0, 40.0)))),
            (NodeId(10), sv),
            (NodeId(11), multi),
            (NodeId(12), make_run("top\n", Some(Rect::new(0.0, 30.0, 100.0, 50.0)))),
            (NodeId(13), make_run("a😀\n", Some(Rect::new(0.0, 50.0, 100.0, 70.0)))),
            (NodeId(14), make_run("mid\n", Some(Rect::new(0.0, 70.0, 100.0, 90.0)))),
            (NodeId(15), make_run("omit\n", None)),
            (NodeId(16), make_run("bot", Some(Rect::new(0.0, 90.0, 100.0, 110.0)))),
            (NodeId(20), long_field),
            (NodeId(21), lbox),
            (NodeId(22), make_line("0:3", Some(Rect::new(0.0, 80.0, 100.0, 95.0)))),
            (NodeId(23), make_line("3:10", Some(Rect::new(0.0, 100.0, 100.0, 120.0)))),
            (NodeId(24), make_line("10:13", Some(Rect::new(0.0, 120.0, 100.0, 140.0)))),
            (NodeId(25), make_line("13:15", Some(Rect::new(0.0, 150.0, 100.0, 170.0)))),
            (NodeId(30), hidden_field),
            (NodeId(31), make_run("hidden", Some(Rect::new(10.0, 200.0, 100.0, 220.0)))),
        ],
    );

    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().visible_utf16_range(), (0, 10));
    // "top\n" (4 UTF-16) is clipped above; "a😀\n" (4 UTF-16) + "mid\n" (4 UTF-16) are visible.
    assert_eq!(tree.node_by_id(NodeId(11)).unwrap().visible_utf16_range(), (4, 8));
    // "aa\n" (3 UTF-16) offscreen; "😀bb\n" (5 UTF-16) + "cc\n" (3 UTF-16) visible -> (3, 8).
    assert_eq!(tree.node_by_id(NodeId(20)).unwrap().visible_utf16_range(), (3, 8));
    assert_eq!(tree.node_by_id(NodeId(30)).unwrap().visible_utf16_range(), (0, 0));
    // Non-text node returns (0, 0).
    assert_eq!(tree.node_by_id(NodeId(0)).unwrap().visible_utf16_range(), (0, 0));
}

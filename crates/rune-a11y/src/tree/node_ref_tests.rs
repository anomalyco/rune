use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;
use crate::tree::A11yTree;

fn build_tree(nodes: Vec<(NodeId, Node)>) -> A11yTree {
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

#[test]
fn children_skips_missing_duplicate_and_non_canonical_edges() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(99), NodeId(1), NodeId(2), NodeId(0)]);
    let mut first = Node::new(Role::GenericContainer);
    first.set_children([NodeId(2)]);
    let tree = build_tree(vec![
        (NodeId(0), root),
        (NodeId(1), first),
        (NodeId(2), Node::new(Role::Button)),
    ]);
    let fwd: Vec<NodeId> = tree.root().children().map(|n| n.id()).collect();
    let rev: Vec<NodeId> = tree.root().children().rev().map(|n| n.id()).collect();
    assert_eq!(fwd, vec![NodeId(1), NodeId(2)]);
    assert_eq!(rev, vec![NodeId(2), NodeId(1)]);
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().children().count(), 0);
}

#[test]
fn cmp_relative_order_matches_relative_index_path_on_deep_branching_tree() {
    let mut nodes = Vec::new();
    let depth = 80u64;
    for i in 0..depth {
        let mut n = Node::new(if i == 0 { Role::Document } else { Role::GenericContainer });
        if i == 40 {
            n.set_children([NodeId(i + 1), NodeId(200), NodeId(201)]);
        } else {
            n.set_children([NodeId(i + 1)]);
        }
        nodes.push((NodeId(i), n));
    }
    nodes.push((NodeId(depth), Node::new(Role::TextRun)));
    let mut branch = Node::new(Role::GenericContainer);
    branch.set_children([NodeId(202), NodeId(203)]);
    nodes.push((NodeId(200), branch));
    nodes.push((NodeId(201), Node::new(Role::Button)));
    nodes.push((NodeId(202), Node::new(Role::TextRun)));
    nodes.push((NodeId(203), Node::new(Role::TextRun)));
    let tree = build_tree(nodes);

    let sample = [0u64, 1, 40, 41, 79, 80, 200, 201, 202, 203];
    for &anc in &[0u64, 40] {
        let anc_id = NodeId(anc);
        for &a in &sample {
            if anc == 40 && a < 40 { continue; }
            let na = tree.node_by_id(NodeId(a)).unwrap();
            let pa = na.relative_index_path(anc_id);
            for &b in &sample {
                if anc == 40 && b < 40 { continue; }
                let nb = tree.node_by_id(NodeId(b)).unwrap();
                let pb = nb.relative_index_path(anc_id);
                assert_eq!(na.cmp_relative_order(&nb, anc_id), pa.cmp(&pb), "anc={anc} a={a} b={b}");
            }
        }
    }
}

#[test]
fn label_from_contents_and_labelled_by_skip_empty_parts() {
    let mut root = Node::new(Role::Window);
    root.set_children([
        NodeId(1),
        NodeId(2),
        NodeId(3),
        NodeId(4),
        NodeId(5),
        NodeId(6),
        NodeId(7),
        NodeId(8),
    ]);

    // 1. Button with leading, middle, and trailing empty Label/Image/TextRun parts.
    let mut mixed_btn = Node::new(Role::Button);
    mixed_btn.set_children([
        NodeId(10),
        NodeId(11),
        NodeId(12),
        NodeId(13),
        NodeId(14),
        NodeId(15),
    ]);
    let mut empty_label = Node::new(Role::Label);
    empty_label.set_value("");
    let mut first_name = Node::new(Role::Label);
    first_name.set_value("lovervoid888");
    let mut empty_image = Node::new(Role::Image);
    empty_image.set_label("");
    let mut empty_runs_label = Node::new(Role::Label);
    empty_runs_label.set_children([NodeId(16)]);
    let mut empty_run = Node::new(Role::TextRun);
    empty_run.set_value("");
    empty_run.set_character_lengths(Vec::<u8>::new());
    let mut second_name = Node::new(Role::Label);
    second_name.set_value("3 Drops");
    let mut trailing_empty = Node::new(Role::Label);
    trailing_empty.set_value("");

    // 2. Button whose descendant parts are all empty -> no computed label.
    let mut all_empty_btn = Node::new(Role::Button);
    all_empty_btn.set_children([NodeId(20), NodeId(21)]);
    let mut all_empty_lbl = Node::new(Role::Label);
    all_empty_lbl.set_value("");
    let mut all_empty_img = Node::new(Role::Image);
    all_empty_img.set_label("");

    // 3. Control named via labelled_by with empty and non-empty targets.
    let mut labelled_mixed = Node::new(Role::Group);
    labelled_mixed.set_labelled_by([
        NodeId(10),
        NodeId(11),
        NodeId(12),
        NodeId(13),
        NodeId(14),
        NodeId(15),
    ]);

    // 4. Control named via labelled_by with only empty targets -> no computed label.
    let mut labelled_all_empty = Node::new(Role::Group);
    labelled_all_empty.set_labelled_by([NodeId(20), NodeId(21)]);

    // 5. Normal multi-part button must keep single spaces between non-empty parts.
    let mut normal_btn = Node::new(Role::Button);
    normal_btn.set_children([NodeId(30), NodeId(31), NodeId(32)]);
    let mut normal_a = Node::new(Role::Label);
    normal_a.set_value("Save");
    let mut normal_img = Node::new(Role::Image);
    normal_img.set_label("icon");
    let mut normal_b = Node::new(Role::Label);
    normal_b.set_value("changes");

    // 6. Direct explicit empty label on a node stays Some("").
    let mut direct_empty_btn = Node::new(Role::Button);
    direct_empty_btn.set_label("");

    // 7. Empty text input keeps value() == Some("") and write_value == Ok(true).
    let mut empty_input = Node::new(Role::TextInput);
    empty_input.set_value("");

    // 8. Standalone empty Label keeps value() == Some("") and write_value == Ok(true).
    let mut standalone_empty_label = Node::new(Role::Label);
    standalone_empty_label.set_value("");

    let tree = build_tree(vec![
        (NodeId(0), root),
        (NodeId(1), mixed_btn),
        (NodeId(2), all_empty_btn),
        (NodeId(3), labelled_mixed),
        (NodeId(4), labelled_all_empty),
        (NodeId(5), normal_btn),
        (NodeId(6), direct_empty_btn),
        (NodeId(7), empty_input),
        (NodeId(8), standalone_empty_label),
        (NodeId(10), empty_label),
        (NodeId(11), first_name),
        (NodeId(12), empty_image),
        (NodeId(13), empty_runs_label),
        (NodeId(14), second_name),
        (NodeId(15), trailing_empty),
        (NodeId(16), empty_run),
        (NodeId(20), all_empty_lbl),
        (NodeId(21), all_empty_img),
        (NodeId(30), normal_a),
        (NodeId(31), normal_img),
        (NodeId(32), normal_b),
    ]);

    assert_eq!(
        tree.node_by_id(NodeId(1)).unwrap().label().as_deref(),
        Some("lovervoid888 3 Drops"),
    );
    assert_eq!(tree.node_by_id(NodeId(2)).unwrap().label(), None);
    assert_eq!(
        tree.node_by_id(NodeId(3)).unwrap().label().as_deref(),
        Some("lovervoid888 3 Drops"),
    );
    assert_eq!(tree.node_by_id(NodeId(4)).unwrap().label(), None);
    assert_eq!(
        tree.node_by_id(NodeId(5)).unwrap().label().as_deref(),
        Some("Save icon changes"),
    );
    assert_eq!(
        tree.node_by_id(NodeId(6)).unwrap().label().as_deref(),
        Some(""),
    );

    let input = tree.node_by_id(NodeId(7)).unwrap();
    assert!(input.has_value());
    assert_eq!(input.value().as_deref(), Some(""));
    let mut buf = String::new();
    assert_eq!(input.write_value(&mut buf), Ok(true));
    assert_eq!(buf, "");

    let standalone = tree.node_by_id(NodeId(8)).unwrap();
    assert_eq!(standalone.value().as_deref(), Some(""));
    let mut buf2 = String::new();
    assert_eq!(standalone.write_value(&mut buf2), Ok(true));
    assert_eq!(buf2, "");
}

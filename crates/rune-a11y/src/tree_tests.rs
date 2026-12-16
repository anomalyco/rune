use crate::filter::{FilterResult, common_filter, common_filter_with_root_exception};
use crate::geometry::{Affine, Point, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, Role};
use crate::tree::{A11yTree, BridgeChangeHandler, ChangeFlags, NodeRef};

#[derive(Default)]
struct Log {
    added: Vec<NodeId>,
    updated: Vec<(NodeId, ChangeFlags)>,
    removed: Vec<NodeId>,
    focus_moves: Vec<(Option<NodeId>, Option<NodeId>)>,
}

impl BridgeChangeHandler for Log {
    fn node_added(&mut self, node: &NodeRef<'_>) {
        self.added.push(node.id());
    }
    fn node_updated(&mut self, _old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
        self.updated.push((new.id(), flags));
    }
    fn focus_moved(&mut self, old: Option<&NodeRef<'_>>, new: Option<&NodeRef<'_>>) {
        self.focus_moves
            .push((old.map(NodeRef::id), new.map(NodeRef::id)));
    }
    fn node_removed(&mut self, node: &NodeRef<'_>) {
        self.removed.push(node.id());
    }
}

fn full_update(root: NodeId, focus: NodeId, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus,
        kind: UpdateKind::Full,
    }
}

#[test]
fn node_inline_size_stays_within_128_bytes() {
    #[cfg(target_pointer_width = "64")]
    assert!(core::mem::size_of::<Node>() <= 128);
}

#[test]
fn focus_only_and_incremental_updates_preserve_exact_old_and_new_views() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2)]);
    let mut b1 = Node::new(Role::Button);
    b1.set_label("Save");
    b1.set_bounds(Rect::new(0.0, 0.0, 80.0, 30.0));
    b1.add_action(Action::Focus);
    let mut b2 = Node::new(Role::Button);
    b2.set_label("Cancel");
    b2.set_bounds(Rect::new(90.0, 0.0, 170.0, 30.0));
    b2.add_action(Action::Focus);

    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(1), vec![(NodeId(0), root), (NodeId(1), b1), (NodeId(2), b2)]),
        true,
    );
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(1)));

    // O(1) FocusOnly update
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: Vec::new(),
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::FocusOnly,
        },
        &mut log,
    );
    assert!(log.added.is_empty() && log.removed.is_empty());
    assert_eq!(
        log.updated,
        vec![
            (NodeId(1), ChangeFlags::SELECTION_OR_STATE),
            (NodeId(2), ChangeFlags::SELECTION_OR_STATE),
        ]
    );
    assert_eq!(log.focus_moves, vec![(Some(NodeId(1)), Some(NodeId(2)))]);
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(2)));

    // Incremental label update + subtree removal
    struct LabelCheck(Option<String>, Option<String>);
    impl BridgeChangeHandler for LabelCheck {
        fn node_added(&mut self, _: &NodeRef<'_>) {}
        fn node_updated(&mut self, old: &NodeRef<'_>, new: &NodeRef<'_>, flags: ChangeFlags) {
            if new.id() == NodeId(2) {
                assert!(flags.contains(ChangeFlags::TEXT_OR_VALUE));
                self.0 = old.label();
                self.1 = new.label();
            }
        }
        fn focus_moved(&mut self, _: Option<&NodeRef<'_>>, _: Option<&NodeRef<'_>>) {}
        fn node_removed(&mut self, _: &NodeRef<'_>) {}
    }

    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(2)]);
    let mut b2_new = Node::new(Role::Button);
    b2_new.set_label("Close");
    b2_new.set_bounds(Rect::new(90.0, 0.0, 170.0, 30.0));
    let mut check = LabelCheck(None, None);
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(0), root2), (NodeId(2), b2_new)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Incremental,
        },
        &mut check,
    );
    assert_eq!(check.0.as_deref(), Some("Cancel"));
    assert_eq!(check.1.as_deref(), Some("Close"));
    assert!(tree.node_by_id(NodeId(1)).is_none(), "detached child must be pruned");
}

#[test]
fn scrolled_only_reports_bounds_and_scroll_flags_and_hit_tests_through_transform() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    root.set_children([NodeId(1)]);
    let mut scroller = Node::new(Role::ScrollView);
    scroller.set_clips_children();
    scroller.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    scroller.set_transform(Affine::translate((0.0, -40.0)));
    scroller.set_scroll_y(40.0);
    scroller.set_children([NodeId(2)]);
    let mut item = Node::new(Role::Button);
    item.set_bounds(Rect::new(10.0, 50.0, 110.0, 80.0));

    let mut tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![(NodeId(0), root), (NodeId(1), scroller.clone()), (NodeId(2), item)],
        ),
        true,
    );
    assert_eq!(
        tree.root().node_at_point(Point::new(20.0, 20.0), &common_filter).map(|n| n.id()),
        Some(NodeId(2)),
    );

    scroller.set_transform(Affine::translate((0.0, -60.0)));
    scroller.set_scroll_y(60.0);
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), scroller)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::ScrolledOnly,
        },
        &mut log,
    );
    assert_eq!(log.updated.len(), 1);
    assert!(log.updated[0].1.contains(ChangeFlags::BOUNDS_OR_TRANSFORM));
    assert!(log.updated[0].1.contains(ChangeFlags::NUMERIC_OR_SCROLL));
}

#[test]
fn common_filter_keeps_one_offscreen_scroll_buffer_and_root_exception() {
    let mut root = Node::new(Role::GenericContainer);
    root.set_children([NodeId(1)]);
    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
    scroll.set_children([NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6)]);
    let mk = |y0: f64, y1: f64| {
        let mut n = Node::new(Role::Button);
        n.set_bounds(Rect::new(0.0, y0, 100.0, y1));
        n
    };
    let tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![
                (NodeId(0), root),
                (NodeId(1), scroll),
                (NodeId(2), mk(-40.0, -20.0)),
                (NodeId(3), mk(-20.0, 0.0)),
                (NodeId(4), mk(0.0, 20.0)),
                (NodeId(5), mk(20.0, 40.0)),
                (NodeId(6), mk(40.0, 60.0)),
            ],
        ),
        false,
    );
    assert_eq!(common_filter(&tree.node_by_id(NodeId(0)).unwrap()), FilterResult::ExcludeNode);
    assert_eq!(
        common_filter_with_root_exception(&tree.node_by_id(NodeId(0)).unwrap()),
        FilterResult::Include
    );
    assert_eq!(common_filter(&tree.node_by_id(NodeId(2)).unwrap()), FilterResult::ExcludeSubtree);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(3)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(4)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(5)).unwrap()), FilterResult::Include);
    assert_eq!(common_filter(&tree.node_by_id(NodeId(6)).unwrap()), FilterResult::ExcludeSubtree);
}

#[test]
fn shared_tree_transaction_explicit_remove_and_eq_ignoring_geometry() {
    use crate::{DetachMode, NodeEntry, SharedA11yTree};

    assert!(core::mem::size_of::<NodeEntry>() <= 152);

    let shared = SharedA11yTree::empty();
    assert!(shared.read().is_empty());

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Save");
    btn.set_bounds(Rect::new(0.0, 0.0, 80.0, 24.0));
    let mut lbl = Node::new(Role::Label);
    lbl.set_value("Ready");

    shared.write().reset_full_with_prints(
        TreeInfo::new(NodeId(0)),
        TreeId::ROOT,
        NodeId(1),
        1,
        vec![
            (NodeId(0), root.clone(), 10),
            (NodeId(1), btn.clone(), 11),
            (NodeId(2), lbl.clone(), 12),
        ],
    );
    shared.write().set_host_focused(true);

    {
        let tree = shared.read();
        assert_eq!(tree.node_count(), 3);
        assert_eq!(tree.entry(NodeId(1)).unwrap().print, 11);
        assert_eq!(tree.entry(NodeId(1)).unwrap().pass, 1);
        assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
    }

    // `eq_ignoring_geometry` ignores bounds and transform, even when NodeMore only holds transform.
    let mut moved_btn = btn.clone();
    moved_btn.set_bounds(Rect::new(10.0, 20.0, 90.0, 44.0));
    moved_btn.set_transform(Affine::translate((5.0, 6.0)));
    assert_ne!(btn, moved_btn);
    assert!(btn.eq_ignoring_geometry(&moved_btn));
    assert!(moved_btn.eq_ignoring_geometry(&btn));

    let mut renamed_btn = moved_btn.clone();
    renamed_btn.set_label("Saved");
    assert!(!btn.eq_ignoring_geometry(&renamed_btn));

    // ScrolledOnly equal-node upsert is a zero-event fast path.
    let mut log = Log::default();
    shared.write().transact(
        UpdateKind::ScrolledOnly,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            let outcome = tx.upsert(NodeId(1), btn.clone(), 99, 2, true);
            assert!(!outcome.changed);
        },
        &mut log,
    );
    assert!(log.updated.is_empty());
    assert_eq!(shared.read().entry(NodeId(1)).unwrap().print, 99);
    assert_eq!(shared.read().entry(NodeId(1)).unwrap().pass, 2);

    // Explicit removal + root update delivers node_removed with pre-tx NodeRef intact.
    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(1)]);
    let mut log = Log::default();
    shared.write().transact(
        UpdateKind::Incremental,
        DetachMode::Explicit,
        NodeId(1),
        |tx| {
            let out = tx.upsert(NodeId(0), root2, 20, 3, false);
            assert!(out.structure_changed);
            assert!(tx.mark_pass(NodeId(1), 3));
            assert!(tx.remove_known(NodeId(2)));
        },
        &mut log,
    );
    assert_eq!(log.removed, vec![NodeId(2)]);
    assert!(!shared.read().contains_node(NodeId(2)));
    assert_eq!(
        shared.read().tracked_node_heap_bytes(),
        shared.read().exact_node_heap_bytes()
    );

    // Focus-only O(1) swap.
    let mut log = Log::default();
    shared.write().apply_focus_only(NodeId(0), &mut log);
    assert_eq!(log.focus_moves, vec![(Some(NodeId(1)), Some(NodeId(0)))]);

    // Cyclic children graphs terminate cleanly in link_parents without infinite loops.
    let mut cyc_root = Node::new(Role::Window);
    cyc_root.set_children([NodeId(10)]);
    let mut cyc_a = Node::new(Role::Group);
    cyc_a.set_children([NodeId(11)]);
    let mut cyc_b = Node::new(Role::Group);
    cyc_b.set_children([NodeId(10), NodeId(0)]);
    let cyc_tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![(NodeId(0), cyc_root), (NodeId(10), cyc_a), (NodeId(11), cyc_b)],
        ),
        true,
    );
    assert_eq!(cyc_tree.node_by_id(NodeId(10)).unwrap().parent_id(), Some(NodeId(0)));
    assert_eq!(cyc_tree.node_by_id(NodeId(11)).unwrap().parent_id(), Some(NodeId(10)));
}

#[test]
fn reparenting_existing_child_into_new_container_keeps_child_and_updates_parent() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut leaf = Node::new(Role::Button);
    leaf.set_label("Keep me");
    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(1), vec![(NodeId(0), root), (NodeId(1), leaf)]),
        true,
    );

    // Wrap existing child `NodeId(1)` inside a newly inserted container `NodeId(2)` in one delta.
    let mut root2 = Node::new(Role::Window);
    root2.set_children([NodeId(2)]);
    let mut wrapper = Node::new(Role::Group);
    wrapper.set_children([NodeId(1)]);
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(0), root2), (NodeId(2), wrapper)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );

    assert!(log.removed.is_empty(), "reparented child must not be pruned");
    assert!(
        log.updated.iter().any(|&(id, f)| id == NodeId(1) && f.contains(ChangeFlags::RELATIONS_OR_META)),
        "reparented child must emit node_updated with RELATIONS_OR_META"
    );
    let kept = tree.node_by_id(NodeId(1)).expect("reparented child survives");
    assert_eq!(kept.label().as_deref(), Some("Keep me"));
    assert_eq!(kept.parent_id(), Some(NodeId(2)));
    assert_eq!(kept.parent_and_index().map(|(p, i)| (p.id(), i)), Some((NodeId(2), 0)));
}

#[test]
fn active_descendant_resolves_focus_and_emits_focus_moved() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut list = Node::new(Role::ListBox);
    list.set_children([NodeId(2), NodeId(3)]);
    list.set_active_descendant(NodeId(2));
    let mut opt1 = Node::new(Role::ListBoxOption);
    opt1.set_label("Alpha");
    let mut opt2 = Node::new(Role::ListBoxOption);
    opt2.set_label("Beta");

    let mut tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(1),
            vec![(NodeId(0), root), (NodeId(1), list.clone()), (NodeId(2), opt1), (NodeId(3), opt2)],
        ),
        true,
    );
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(2)));
    assert!(tree.node_by_id(NodeId(2)).unwrap().is_focused());
    assert!(!tree.node_by_id(NodeId(1)).unwrap().is_focused());

    // Change active_descendant from opt1 -> opt2 while container `NodeId(1)` keeps `update.focus`.
    list.set_active_descendant(NodeId(3));
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), list)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );
    assert_eq!(log.focus_moves, vec![(Some(NodeId(2)), Some(NodeId(3)))]);
    assert_eq!(tree.focus().map(|n| n.id()), Some(NodeId(3)));
    assert!(tree.node_by_id(NodeId(3)).unwrap().is_focused());
}

#[test]
fn hidden_ancestor_inherits_to_descendants_unless_focused() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut hidden_box = Node::new(Role::GenericContainer);
    hidden_box.set_hidden();
    hidden_box.set_children([NodeId(2), NodeId(3)]);
    let mut child = Node::new(Role::Button);
    child.set_label("Hidden");
    let mut focused_child = Node::new(Role::Button);
    focused_child.set_label("Focused");

    let tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(3),
            vec![
                (NodeId(0), root),
                (NodeId(1), hidden_box),
                (NodeId(2), child),
                (NodeId(3), focused_child),
            ],
        ),
        true,
    );
    let hidden_desc = tree.node_by_id(NodeId(2)).unwrap();
    assert!(hidden_desc.is_hidden());
    assert_eq!(common_filter(&hidden_desc), FilterResult::ExcludeSubtree);

    let focused_desc = tree.node_by_id(NodeId(3)).unwrap();
    assert!(focused_desc.is_hidden());
    assert_eq!(common_filter(&focused_desc), FilterResult::Include);
}

#[test]
fn relations_change_flag_fires_independently_and_text_run_skips_node_more() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1), NodeId(2)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Old");
    let mut lbl = Node::new(Role::Label);
    lbl.set_value("Target");
    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(0), vec![(NodeId(0), root), (NodeId(1), btn), (NodeId(2), lbl)]),
        true,
    );

    let mut btn2 = Node::new(Role::Button);
    btn2.set_label("New");
    btn2.set_labelled_by([NodeId(2)]);
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), btn2)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );
    assert_eq!(log.updated.len(), 1);
    assert!(log.updated[0].1.contains(ChangeFlags::TEXT_OR_VALUE));
    assert!(log.updated[0].1.contains(ChangeFlags::RELATIONS_OR_META));

    // Plain TextRun with text_direction + metrics never allocates `NodeMore`.
    let mut run = Node::new(Role::TextRun);
    run.set_value("hello");
    run.set_bounds(Rect::new(0.0, 0.0, 40.0, 16.0));
    run.set_text_direction(crate::TextDirection::LeftToRight);
    run.set_character_lengths([1, 1, 1, 1, 1]);
    run.set_character_positions([0.0, 8.0, 16.0, 24.0, 32.0]);
    run.set_character_widths([8.0; 5]);
    run.set_word_starts([0]);
    assert!(run.more_ref().is_none(), "plain TextRun must not allocate NodeMore");
}
#[test]
fn incremental_relink_rejects_root_back_edge_and_ancestor_cycles() {
    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut parent = Node::new(Role::Group);
    parent.set_children([NodeId(2)]);
    let mut child = Node::new(Role::Group);
    child.set_label("Leaf");

    let mut tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![(NodeId(0), root), (NodeId(1), parent), (NodeId(2), child)],
        ),
        true,
    );

    // Attempt to make `child` list both `root` (root back-edge), `parent` (ancestor cycle),
    // and `child` itself (self-loop) in an incremental update.
    let mut bad_child = Node::new(Role::Group);
    bad_child.set_label("Leaf");
    bad_child.set_children([NodeId(0), NodeId(1), NodeId(2)]);
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(2), bad_child)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );

    assert_eq!(tree.node_by_id(NodeId(0)).unwrap().parent_id(), None);
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().parent_id(), Some(NodeId(0)));
    assert_eq!(tree.node_by_id(NodeId(2)).unwrap().parent_id(), Some(NodeId(1)));
    // Ancestor walk (e.g. `transform()`) terminates cleanly with zero cycles.
    let _ = tree.node_by_id(NodeId(2)).unwrap().transform();
}

#[test]
fn panicking_transaction_body_rolls_back_nodes_and_clears_scratch() {
    use crate::{DetachMode, NoopChangeHandler};

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Original");
    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(1), vec![(NodeId(0), root), (NodeId(1), btn)]),
        true,
    );
    let before_bytes = tree.tracked_node_heap_bytes();

    let panicked = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Explicit,
            NodeId(0),
            |tx| {
                let mut mutated = Node::new(Role::Button);
                mutated.set_label("Mutated before panic");
                let _ = tx.upsert(NodeId(1), mutated, 42, 2, false);
                let extra = Node::new(Role::Label);
                let _ = tx.upsert(NodeId(99), extra, 43, 2, false);
                panic!("simulated body unwind");
            },
            &mut NoopChangeHandler,
        );
    }));
    assert!(panicked.is_err());
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().label().as_deref(), Some("Original"));
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().parent_id(), Some(NodeId(0)));
    assert!(!tree.contains_node(NodeId(99)));
    assert_eq!(tree.focus_id(), NodeId(1));
    assert_eq!(tree.tracked_node_heap_bytes(), before_bytes);
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
}
#[test]
fn language_property_inherits_tracks_heap_and_marks_relations_or_meta() {
    let mut root = Node::new(Role::Window);
    root.set_language("ja");
    root.set_children([NodeId(1)]);
    let mut label = Node::new(Role::Label);
    label.set_value("山田");
    let mut tree = A11yTree::new(
        full_update(NodeId(0), NodeId(0), vec![(NodeId(0), root), (NodeId(1), label)]),
        true,
    );
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().language(), Some("ja"));
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());

    let mut updated = Node::new(Role::Label);
    updated.set_value("山田");
    updated.set_language("zh-Hant");
    assert!(!tree.node_by_id(NodeId(1)).unwrap().data().eq_ignoring_geometry(&updated));

    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), updated)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );
    assert!(log.updated.iter().any(|(id, f)| *id == NodeId(1) && f.contains(ChangeFlags::RELATIONS_OR_META)));
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().language(), Some("zh-Hant"));
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());

    let mut cleared = Node::new(Role::Label);
    cleared.set_value("山田");
    cleared.set_author_id("canon");
    let baseline_bytes = cleared.heap_bytes();
    let baseline = cleared.clone();
    cleared.set_language("fr");
    assert!(cleared.heap_bytes() > baseline_bytes);
    cleared.clear_language();
    assert_eq!(cleared.language(), None);
    assert_eq!(cleared.heap_bytes(), baseline_bytes);
    assert_eq!(cleared, baseline);
    assert!(cleared.eq_ignoring_geometry(&baseline));
}

#[test]
fn language_empty_tag_stops_inheritance_and_marks_relations_or_meta() {
    let mut root = Node::new(Role::Window);
    root.set_language("fr");
    root.set_children([NodeId(1), NodeId(2)]);

    let inherited = Node::new(Role::Label);
    let mut reset = Node::new(Role::GenericContainer);
    reset.set_language("");
    reset.set_children([NodeId(3), NodeId(4)]);
    let reset_child = Node::new(Role::Label);
    let mut reset_override = Node::new(Role::Label);
    reset_override.set_language("de");

    let mut tree = A11yTree::new(
        full_update(
            NodeId(0),
            NodeId(0),
            vec![
                (NodeId(0), root),
                (NodeId(1), inherited),
                (NodeId(2), reset),
                (NodeId(3), reset_child),
                (NodeId(4), reset_override),
            ],
        ),
        true,
    );
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().language(), Some("fr"));
    assert_eq!(tree.node_by_id(NodeId(2)).unwrap().data().language(), Some(""));
    assert_eq!(tree.node_by_id(NodeId(2)).unwrap().language(), None);
    assert_eq!(tree.node_by_id(NodeId(3)).unwrap().language(), None);
    assert_eq!(tree.node_by_id(NodeId(4)).unwrap().language(), Some("de"));
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());

    let mut now_reset = Node::new(Role::Label);
    now_reset.set_language("");
    assert!(!tree.node_by_id(NodeId(1)).unwrap().data().eq_ignoring_geometry(&now_reset));
    let mut log = Log::default();
    tree.apply_update(
        TreeUpdate {
            nodes: vec![(NodeId(1), now_reset)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
        &mut log,
    );
    assert!(log.updated.iter().any(|(id, f)| *id == NodeId(1) && f.contains(ChangeFlags::RELATIONS_OR_META)));
    assert_eq!(tree.node_by_id(NodeId(1)).unwrap().language(), None);
    assert_eq!(tree.tracked_node_heap_bytes(), tree.exact_node_heap_bytes());
}

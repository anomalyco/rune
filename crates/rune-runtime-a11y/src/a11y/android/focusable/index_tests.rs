//! Unit and randomized parity tests for incremental [`AndroidTreeIndex`] updates.

use rune_a11y::{
    A11yTree, Action, ActionData, Affine, BridgeChangeHandler, ChangeFlags, CustomAction, Node,
    NodeId, NodeRef, Orientation, Rect, Role, SharedA11yTree, Toggled, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
};

use super::super::semantics::{
    AndroidNodeSemantics, CONTENT_CHANGE_TYPE_PANE_APPEARED, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED,
    CONTENT_CHANGE_TYPE_PANE_TITLE, FOCUS_NONE,
};
use super::{AndroidNodeProps, AndroidTreeIndex, NodeQuery, TeeChangeHandler};

struct Rng(u64);

impl Rng {
    fn next_u32(&mut self) -> u32 {
        let mut x = self.0;
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        self.0 = x;
        (x >> 32) as u32
    }

    fn range(&mut self, n: usize) -> usize {
        if n == 0 {
            0
        } else {
            (self.next_u32() as usize) % n
        }
    }

    fn coin(&mut self) -> bool {
        (self.next_u32() & 1) == 1
    }
}

fn full_tree(root: NodeId, focus: NodeId, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus,
        kind: UpdateKind::Full,
    }
}

fn delta_update(focus: NodeId, nodes: Vec<(NodeId, Node)>, kind: UpdateKind) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: None,
        tree_id: TreeId::ROOT,
        focus,
        kind,
    }
}

fn normalize_semantics(mut s: AndroidNodeSemantics) -> AndroidNodeSemantics {
    for a in &mut s.custom_actions {
        a.android_id = 0;
    }
    s
}

fn assert_parity(
    inc: &mut AndroidTreeIndex,
    shared: &SharedA11yTree,
    all_ids: &[NodeId],
    label: &str,
) {
    let mut fresh = AndroidTreeIndex::default();
    let _ = fresh.sync_shared_and_pane_events(shared.clone());
    inc.ensure_indexed();
    assert_eq!(inc.focus_is_root(), fresh.focus_is_root(), "{label}: focus_is_root");
    assert_eq!(inc.active_panes_snapshot(), fresh.active_panes_snapshot(), "{label}: panes");
    for &id in all_ids {
        assert_eq!(inc.props_for_node(id), fresh.props_for_node(id), "{label}: props {id:?}");
        assert_eq!(
            inc.indexed_bounds(id),
            fresh.indexed_bounds(id),
            "{label}: bounds {id:?}"
        );
        let inc_sem = inc.semantics_for_node(id);
        let fresh_sem = fresh.semantics_for_node(id);
        for ca in &inc_sem.custom_actions {
            let req = inc
                .resolve_custom_action_for_node(id, ca.android_id)
                .unwrap_or_else(|| panic!("{label}: custom action roundtrip failed for {id:?}"));
            assert_eq!(req.data, Some(ActionData::CustomAction(ca.custom_id)));
        }
        assert_eq!(
            normalize_semantics(inc_sem),
            normalize_semantics(fresh_sem),
            "{label}: semantics {id:?}"
        );
    }
}

impl AndroidTreeIndex {
    fn active_panes_snapshot(&mut self) -> Vec<(NodeId, String, &'static str, bool)> {
        self.ensure_indexed();
        let src = if self.panes_changed_since_diff {
            &self.pending_panes
        } else {
            &self.active_panes
        };
        src.iter()
            .map(|(id, p)| (*id, p.title.clone(), p.class_name, p.is_root))
            .collect()
    }
}

#[derive(Default)]
struct CountingHandler {
    added: usize,
    updated: usize,
    removed: usize,
}

impl BridgeChangeHandler for CountingHandler {
    fn node_added(&mut self, _node: &NodeRef<'_>) {
        self.added += 1;
    }
    fn node_updated(&mut self, _old: &NodeRef<'_>, _new: &NodeRef<'_>, _flags: ChangeFlags) {
        self.updated += 1;
    }
    fn focus_moved(&mut self, _old: Option<&NodeRef<'_>>, _new: Option<&NodeRef<'_>>) {}
    fn node_removed(&mut self, _node: &NodeRef<'_>) {
        self.removed += 1;
    }
}

#[test]
fn single_node_edits_are_incremental_on_large_list() {
    let root = NodeId(1);
    let list = NodeId(2);
    let count = 200u64;
    let mut list_kids = Vec::with_capacity(count as usize);
    let mut nodes = Vec::new();
    for i in 0..count {
        let li_id = NodeId(100 + i * 2);
        let lbl_id = NodeId(101 + i * 2);
        list_kids.push(li_id);
        let mut li = Node::new(Role::ListItem);
        li.set_children(vec![lbl_id]);
        li.set_bounds(Rect::new(0.0, (i * 40) as f64, 300.0, ((i + 1) * 40) as f64));
        let mut lbl = Node::new(Role::Label);
        lbl.set_value(format!("Row {i}"));
        lbl.set_bounds(Rect::new(0.0, (i * 40) as f64, 300.0, ((i + 1) * 40) as f64));
        nodes.push((li_id, li));
        nodes.push((lbl_id, lbl));
    }
    let mut list_node = Node::new(Role::List);
    list_node.set_size_of_set(count as usize);
    list_node.set_children(list_kids.clone());
    let mut root_node = Node::new(Role::Window);
    root_node.set_label("Home");
    root_node.set_children(vec![list]);
    nodes.push((root, root_node));
    nodes.push((list, list_node));

    let mut idx = AndroidTreeIndex::default();
    assert!(idx.apply_update_and_pane_events(&full_tree(root, root, nodes)).is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);

    // 1. Update a single label's text: only label + enclosing ListItem visited.
    let mut lbl50 = Node::new(Role::Label);
    lbl50.set_value("Updated 50");
    lbl50.set_bounds(Rect::new(0.0, 2000.0, 300.0, 2040.0));
    assert!(idx
        .apply_update_and_pane_events(&delta_update(
            root,
            vec![(NodeId(201), lbl50.clone())],
            UpdateKind::Incremental,
        ))
        .is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert!(idx.stats.last_visited <= 2, "visited {} nodes", idx.stats.last_visited);

    // 2. Irrelevant field (scroll_y) visits 0 nodes.
    let mut list_scrolled = Node::new(Role::List);
    list_scrolled.set_size_of_set(count as usize);
    list_scrolled.set_children(list_kids);
    list_scrolled.set_scroll_y(123.0);
    assert!(idx
        .apply_update_and_pane_events(&delta_update(
            root,
            vec![(list, list_scrolled)],
            UpdateKind::ScrolledOnly,
        ))
        .is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(idx.stats.last_visited, 0);

    // 3. Bounds-only update visits 1 node.
    lbl50.set_bounds(Rect::new(4.0, 2000.0, 296.0, 2040.0));
    assert!(idx
        .apply_update_and_pane_events(&delta_update(
            root,
            vec![(NodeId(201), lbl50)],
            UpdateKind::Incremental,
        ))
        .is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(idx.stats.last_visited, 1);
    assert_eq!(idx.indexed_bounds(NodeId(201)), Some([4, 2000, 296, 2040]));
}

#[test]
fn tee_change_handler_and_sync_shared_delta_preserve_pane_events_and_bindings() {
    let root = NodeId(1);
    let dlg = NodeId(2);
    let lbl = NodeId(3);
    let mut r = Node::new(Role::Window);
    r.set_label("App");
    r.set_children(vec![lbl]);
    let mut l = Node::new(Role::Label);
    l.set_value("Old title");
    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(root, root, vec![(root, r), (lbl, l)]),
        true,
    ));

    let mut idx = AndroidTreeIndex::default();
    assert!(idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);

    fn run_delta(
        idx: &mut AndroidTreeIndex,
        shared: &SharedA11yTree,
        apply: &mut dyn FnMut(&mut A11yTree, &mut dyn BridgeChangeHandler),
    ) -> (Vec<super::super::semantics::PaneEvent>, CountingHandler) {
        let mut delta = idx.begin_delta(shared);
        let mut inner = CountingHandler::default();
        {
            let mut tree = shared.write();
            let mut tee = TeeChangeHandler::new(&mut inner, &mut delta);
            apply(&mut tree, &mut tee);
        }
        let events = idx.sync_shared_delta_and_pane_events(shared.clone(), delta);
        (events, inner)
    }

    // Add dialog labelled by `lbl`.
    let (ev1, c1) = run_delta(&mut idx, &shared, &mut |tree, h| {
        let mut r2 = Node::new(Role::Window);
        r2.set_label("App");
        r2.set_children(vec![lbl, dlg]);
        let mut d = Node::new(Role::Dialog);
        d.set_labelled_by(vec![lbl]);
        tree.apply_update(
            delta_update(root, vec![(root, r2), (dlg, d)], UpdateKind::Incremental),
            h,
        );
    });
    assert!(c1.added >= 1 && c1.updated >= 1);
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(ev1.len(), 1);
    assert_eq!(ev1[0].change_type, CONTENT_CHANGE_TYPE_PANE_APPEARED);
    assert_eq!(ev1[0].title, "Old title");
    idx.bind_virtual_view(42, dlg);

    // Mutate `lbl` value -> dialog pane title updates via reverse `labelled_by`.
    let (ev2, _) = run_delta(&mut idx, &shared, &mut |tree, h| {
        let mut l2 = Node::new(Role::Label);
        l2.set_value("New title");
        tree.apply_update(delta_update(root, vec![(lbl, l2)], UpdateKind::Incremental), h);
    });
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(ev2.len(), 1);
    assert_eq!(ev2[0].virtual_view_id, 42);
    assert_eq!(ev2[0].change_type, CONTENT_CHANGE_TYPE_PANE_TITLE);
    assert_eq!(ev2[0].title, "New title");

    // Remove dialog -> PANE_DISAPPEARED keeps vvid 42, then binding is pruned.
    let (ev3, c3) = run_delta(&mut idx, &shared, &mut |tree, h| {
        let mut r3 = Node::new(Role::Window);
        r3.set_label("App");
        r3.set_children(vec![lbl]);
        tree.apply_update(delta_update(root, vec![(root, r3)], UpdateKind::Incremental), h);
    });
    assert_eq!(c3.removed, 1);
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(ev3.len(), 1);
    assert_eq!(ev3[0].virtual_view_id, 42);
    assert_eq!(ev3[0].change_type, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED);
    assert!(idx.resolve_custom_action(42, 0x3F00_0000).is_none());
    assert!(idx.vvid_to_node.get(&42).is_none());
    assert!(idx.node_to_vvid.get(&dlg.0).is_none());
}

#[test]
fn ambiguous_query_lookup_prefers_earliest_preorder_and_batch_fallback_is_exact() {
    let root = NodeId(1);
    let grp = NodeId(2);
    let a = NodeId(3);
    let b = NodeId(4);
    let mut r = Node::new(Role::Window);
    r.set_children(vec![a, grp]);
    let mut g = Node::new(Role::ListItem);
    g.set_children(vec![b]);
    let mut la = Node::new(Role::Label);
    la.set_value("Same");
    la.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0));
    let mut lb = Node::new(Role::Label);
    lb.set_value("Same");
    lb.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0));

    let mut idx = AndroidTreeIndex::default();
    idx.apply_update(&full_tree(
        root,
        root,
        vec![(root, r), (grp, g), (a, la.clone()), (b, lb)],
    ));
    let q = NodeQuery {
        class_name: "android.widget.TextView",
        bounds_px: Some([0, 0, 10, 10]),
        content_description: Some("Same"),
        text: None,
        child_count: 0,
        focusable: false,
        clickable: false,
    };
    assert_eq!(
        AndroidNodeProps::from_flags(idx.flags_for_query(&q)),
        AndroidNodeProps {
            screen_reader_focusable: true,
            heading: false,
        }
    );
    assert!(idx.semantics_for_query(Some(9), FOCUS_NONE, &q).is_empty());

    // Two un-flushed apply_update calls fall back cleanly to a full rebuild.
    let before_full = idx.stats.full_rebuilds;
    let mut la2 = la.clone();
    la2.set_value("One");
    let mut la3 = la;
    la3.set_value("Two");
    idx.apply_update(&delta_update(root, vec![(a, la2)], UpdateKind::Incremental));
    idx.apply_update(&delta_update(root, vec![(a, la3)], UpdateKind::Incremental));
    idx.ensure_indexed();
    assert_eq!(idx.stats.full_rebuilds, before_full + 1);
}

#[test]
fn randomized_mutations_match_full_rebuild_parity() {
    const ROLES: [Role; 12] = [
        Role::GenericContainer,
        Role::Group,
        Role::List,
        Role::ListItem,
        Role::Label,
        Role::Button,
        Role::TextRun,
        Role::Table,
        Role::Row,
        Role::Cell,
        Role::Dialog,
        Role::Heading,
    ];
    let mut rng = Rng(0x9E37_79B9_7F4A_7C15);
    let root = NodeId(1);
    let ids: Vec<NodeId> = (1..=20).map(NodeId).collect();

    let mut nodes: Vec<(NodeId, Node)> = Vec::new();
    let mut r = Node::new(Role::Window);
    r.set_label("Root");
    r.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
    nodes.push((root, r));

    let make_node = |rng: &mut Rng, role: Role, kids: Vec<NodeId>| -> Node {
        let mut n = Node::new(role);
        n.set_children(kids);
        if rng.coin() {
            n.set_label(format!("L{}", rng.range(4)));
        }
        if rng.coin() {
            n.set_value(format!("V{}", rng.range(4)));
        }
        if rng.coin() {
            let x = rng.range(20) as f64;
            let y = rng.range(20) as f64;
            n.set_bounds(Rect::new(x, y, x + 40.0, y + 20.0));
        }
        if rng.range(5) == 0 {
            n.set_transform(Affine::translate((rng.range(10) as f64, 0.0)));
        }
        if rng.range(4) == 0 {
            n.add_action(Action::Focus);
        }
        if rng.range(4) == 0 {
            n.add_action(Action::Click);
        }
        if rng.range(5) == 0 {
            n.add_action(Action::CustomAction);
            n.set_custom_actions(vec![CustomAction {
                id: rng.range(6) as i32,
                description: format!("Act{}", rng.range(3)),
            }]);
        }
        if rng.range(6) == 0 {
            n.set_hidden();
        }
        if rng.range(6) == 0 {
            n.set_position_in_set(rng.range(5));
        }
        if rng.range(6) == 0 {
            n.set_column_span(1 + rng.range(2));
        }
        if rng.range(6) == 0 {
            n.set_selected(rng.coin());
        }
        if rng.range(6) == 0 {
            n.set_toggled(Toggled::True);
        }
        if rng.range(6) == 0 {
            n.set_orientation(Orientation::Horizontal);
        }
        if rng.range(6) == 0 {
            n.set_labelled_by(vec![NodeId(2 + rng.range(10) as u64)]);
        }
        n
    };

    let mut cur_kids: [Vec<NodeId>; 21] = std::array::from_fn(|_| Vec::new());
    cur_kids[1] = vec![NodeId(2), NodeId(3), NodeId(4)];
    cur_kids[2] = vec![NodeId(5), NodeId(6), NodeId(7)];
    cur_kids[3] = vec![NodeId(8), NodeId(9)];
    cur_kids[4] = vec![NodeId(10)];
    cur_kids[5] = vec![NodeId(11), NodeId(12)];
    cur_kids[8] = vec![NodeId(13), NodeId(14)];
    let mut cur_nodes: [Option<Node>; 21] = std::array::from_fn(|_| None);
    cur_nodes[1] = Some(nodes[0].1.clone());
    for i in 2..=14 {
        let role = ROLES[rng.range(ROLES.len())];
        let n = make_node(&mut rng, role, cur_kids[i].clone());
        cur_nodes[i] = Some(n.clone());
        nodes.push((NodeId(i as u64), n));
    }

    let shared = SharedA11yTree::new(A11yTree::new(full_tree(root, root, nodes), true));
    let mut inc = AndroidTreeIndex::default();
    let mut ref_idx = AndroidTreeIndex::default();
    assert!(inc.sync_shared_and_pane_events(shared.clone()).is_empty());
    assert!(ref_idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    let mut focus = root;

    for step in 0..160 {
        let mut batch = Vec::new();
        let op = rng.range(5);
        if op == 0 {
            // Focus-only move (including hidden nodes).
            focus = NodeId(1 + rng.range(14) as u64);
        } else if op == 1 {
            // Mutate 1-2 existing live nodes in place.
            for _ in 0..=rng.range(2) {
                let target = 2 + rng.range(13);
                if cur_nodes[target].is_some() {
                    let role = ROLES[rng.range(ROLES.len())];
                    let n = make_node(&mut rng, role, cur_kids[target].clone());
                    cur_nodes[target] = Some(n.clone());
                    batch.push((NodeId(target as u64), n));
                }
            }
        } else if op == 2 {
            // Shuffle children of a parent container (2 or 3).
            let p = if rng.coin() { 2 } else { 3 };
            let k = &mut cur_kids[p];
            if k.len() >= 2 {
                let a = rng.range(k.len());
                let b = rng.range(k.len());
                k.swap(a, b);
            }
            if let Some(ref mut pn) = cur_nodes[p] {
                pn.set_children(cur_kids[p].clone());
                batch.push((NodeId(p as u64), pn.clone()));
            }
        } else if op == 3 {
            // Insert or remove an auxiliary leaf (15..=20) under node 4.
            let leaf = 15 + rng.range(6);
            let lid = NodeId(leaf as u64);
            if let Some(pos) = cur_kids[4].iter().position(|&c| c == lid) {
                cur_kids[4].remove(pos);
                cur_nodes[leaf] = None;
            } else {
                let pos = rng.range(cur_kids[4].len() + 1);
                cur_kids[4].insert(pos, lid);
                let role = ROLES[rng.range(ROLES.len())];
                let n = make_node(&mut rng, role, Vec::new());
                cur_nodes[leaf] = Some(n.clone());
                batch.push((lid, n));
            }
            if let Some(ref mut p4) = cur_nodes[4] {
                p4.set_children(cur_kids[4].clone());
                batch.push((NodeId(4), p4.clone()));
            }
        } else {
            // Bounds/transform/scroll-only edit on one node.
            let target = 2 + rng.range(13);
            if let Some(ref mut n) = cur_nodes[target] {
                let x = rng.range(50) as f64;
                n.set_bounds(Rect::new(x, 0.0, x + 20.0, 15.0));
                if rng.coin() {
                    n.set_scroll_y(rng.range(100) as f64);
                } else if rng.coin() {
                    n.set_transform(Affine::translate((rng.range(15) as f64, 3.0)));
                }
                batch.push((NodeId(target as u64), n.clone()));
            }
        }

        let mut delta = inc.begin_delta(&shared);
        {
            let mut tree = shared.write();
            tree.apply_update(delta_update(focus, batch, UpdateKind::Incremental), &mut delta);
        }
        let inc_ev = inc.sync_shared_delta_and_pane_events(shared.clone(), delta);
        let ref_ev = ref_idx.sync_shared_and_pane_events(shared.clone());
        assert_eq!(inc_ev, ref_ev, "step {step} op {op}: pane_events");
        assert_parity(&mut inc, &shared, &ids, &format!("step {step} op {op}"));
    }
    assert!(
        inc.stats.incremental_updates >= 60,
        "expected majority incremental updates, got {} incremental vs {} full",
        inc.stats.incremental_updates,
        inc.stats.full_rebuilds
    );
}

#[test]
fn cancelling_transforms_still_refresh_child_bounds() {
    let root = NodeId(1);
    let parent = NodeId(2);
    let child = NodeId(3);
    let mut r = Node::new(Role::Window);
    r.set_children(vec![parent]);
    let mut p = Node::new(Role::Group);
    p.set_children(vec![child]);
    let mut c = Node::new(Role::Label);
    c.set_value("Item");
    c.set_bounds(Rect::new(0.0, 0.0, 10.0, 20.0));

    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(root, root, vec![(root, r), (parent, p.clone()), (child, c.clone())]),
        true,
    ));
    let mut idx = AndroidTreeIndex::default();
    assert!(idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    assert_eq!(idx.indexed_bounds(child), Some([0, 0, 10, 20]));

    p.set_transform(Affine::translate((10.0, 0.0)));
    c.set_transform(Affine::translate((-10.0, 0.0)));
    c.set_bounds(Rect::new(0.0, 0.0, 20.0, 20.0));
    let mut delta = idx.begin_delta(&shared);
    {
        let mut tree = shared.write();
        tree.apply_update(
            delta_update(root, vec![(parent, p), (child, c)], UpdateKind::Incremental),
            &mut delta,
        );
    }
    assert!(idx.sync_shared_delta_and_pane_events(shared.clone(), delta).is_empty());
    assert_eq!(idx.stats.full_rebuilds, 1);
    assert_eq!(idx.indexed_bounds(child), Some([0, 0, 20, 20]));
    assert_parity(&mut idx, &shared, &[root, parent, child], "cancelling_transforms");
}

#[test]
fn reordered_sibling_panes_disappear_in_updated_preorder() {
    let root = NodeId(1);
    let a = NodeId(2);
    let b = NodeId(3);
    let mut r = Node::new(Role::Window);
    r.set_children(vec![a, b]);
    let mut da = Node::new(Role::Dialog);
    da.set_label("Alpha");
    let mut db = Node::new(Role::Dialog);
    db.set_label("Beta");

    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(root, root, vec![(root, r.clone()), (a, da), (b, db)]),
        true,
    ));
    let mut idx = AndroidTreeIndex::default();
    let mut ref_idx = AndroidTreeIndex::default();
    assert!(idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    assert!(ref_idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    idx.bind_virtual_view(10, a);
    idx.bind_virtual_view(20, b);
    ref_idx.bind_virtual_view(10, a);
    ref_idx.bind_virtual_view(20, b);

    r.set_children(vec![b, a]);
    let mut d1 = idx.begin_delta(&shared);
    {
        let mut tree = shared.write();
        tree.apply_update(delta_update(root, vec![(root, r.clone())], UpdateKind::Incremental), &mut d1);
    }
    assert_eq!(
        idx.sync_shared_delta_and_pane_events(shared.clone(), d1),
        ref_idx.sync_shared_and_pane_events(shared.clone())
    );

    r.set_children(Vec::new());
    let mut d2 = idx.begin_delta(&shared);
    {
        let mut tree = shared.write();
        tree.apply_update(delta_update(root, vec![(root, r)], UpdateKind::Incremental), &mut d2);
    }
    let inc_ev = idx.sync_shared_delta_and_pane_events(shared.clone(), d2);
    let ref_ev = ref_idx.sync_shared_and_pane_events(shared);
    assert_eq!(inc_ev, ref_ev);
    assert_eq!(inc_ev.len(), 2);
    assert_eq!(inc_ev[0].virtual_view_id, 20);
    assert_eq!(inc_ev[1].virtual_view_id, 10);
    assert_eq!(inc_ev[0].change_type, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED);
    assert_eq!(inc_ev[1].change_type, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED);
}

#[test]
fn scrolled_only_labelled_by_change_and_max_ordinal_saturate() {
    let root = NodeId(1);
    let lbl = NodeId(2);
    let dlg = NodeId(3);
    let list = NodeId(4);
    let i1 = NodeId(5);
    let i2 = NodeId(6);

    let mut r = Node::new(Role::Window);
    r.set_children(vec![lbl, dlg, list]);
    let mut l = Node::new(Role::Label);
    l.set_value("Sheet");
    let mut d = Node::new(Role::Dialog);
    let mut lst = Node::new(Role::List);
    lst.set_children(vec![i1, i2]);
    let mut n1 = Node::new(Role::ListItem);
    n1.set_position_in_set(usize::MAX);
    let n2 = Node::new(Role::ListItem);

    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(
            root,
            root,
            vec![(root, r), (lbl, l), (dlg, d.clone()), (list, lst), (i1, n1), (i2, n2)],
        ),
        true,
    ));
    let mut idx = AndroidTreeIndex::default();
    assert!(idx.sync_shared_and_pane_events(shared.clone()).is_empty());
    assert_eq!(idx.semantics_for_node(i2).collection_item.unwrap().row_index, i32::MAX);

    d.set_labelled_by(vec![lbl]);
    let mut delta = idx.begin_delta(&shared);
    {
        let mut tree = shared.write();
        tree.apply_update(delta_update(root, vec![(dlg, d)], UpdateKind::ScrolledOnly), &mut delta);
    }
    let ev = idx.sync_shared_delta_and_pane_events(shared.clone(), delta);
    assert_eq!(ev.len(), 1);
    assert_eq!(ev[0].change_type, CONTENT_CHANGE_TYPE_PANE_APPEARED);
    assert_eq!(ev[0].title, "Sheet");
    assert_parity(&mut idx, &shared, &[root, lbl, dlg, list, i1, i2], "scrolled_only_labelled_by");
}

#[test]
fn android_scan_labelled_by_skips_empty_parts() {
    let root = NodeId(1);
    let grp = NodeId(2);
    let empty_lbl = NodeId(3);
    let first = NodeId(4);
    let empty_img = NodeId(5);
    let second = NodeId(6);
    let trailing_empty = NodeId(7);

    let mut r = Node::new(Role::Window);
    r.set_children(vec![grp, empty_lbl, first, empty_img, second, trailing_empty]);
    let mut g = Node::new(Role::Group);
    g.set_labelled_by(vec![empty_lbl, first, empty_img, second, trailing_empty]);
    let mut l0 = Node::new(Role::Label);
    l0.set_value("");
    let mut l1 = Node::new(Role::Label);
    l1.set_value("lovervoid888");
    let mut i0 = Node::new(Role::Image);
    i0.set_label("");
    let mut l2 = Node::new(Role::Label);
    l2.set_value("3 Drops");
    let mut l3 = Node::new(Role::Label);
    l3.set_value("");

    let tree = A11yTree::new(
        full_tree(
            root,
            root,
            vec![
                (root, r),
                (grp, g),
                (empty_lbl, l0),
                (first, l1),
                (empty_img, i0),
                (second, l2),
                (trailing_empty, l3),
            ],
        ),
        true,
    );
    let node = &tree.entry(grp).unwrap().node;
    assert_eq!(
        super::scan::android_content_description(&tree, node).as_deref(),
        Some("lovervoid888 3 Drops"),
    );
}

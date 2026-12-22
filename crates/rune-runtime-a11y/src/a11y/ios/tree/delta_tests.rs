//! Unit and parity tests for incremental [`IosTreeState`] delta patching and scratch reuse.

use rune_a11y::{
    A11yTree, Action, CustomAction, Live, Node, NodeId, Rect, Role, SharedA11yTree, Toggled,
    TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::{IosNotification, IosTreeState};
use crate::a11y::tree::ANNOUNCER;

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

fn button(label: &str, bounds: Rect) -> Node {
    let mut n = Node::new(Role::Button);
    n.set_label(label);
    n.set_bounds(bounds);
    n.add_action(Action::Click);
    n.add_action(Action::Focus);
    n
}

#[test]
fn announce_focus_noop_and_leaf_edits_avoid_full_rebuild() {
    let root = NodeId(1);
    let b1 = NodeId(10);
    let b2 = NodeId(11);
    let lbl = NodeId(12);
    let tr = NodeId(13);
    let sc = NodeId(14);

    let mut r = Node::new(Role::Window);
    r.set_children(vec![ANNOUNCER, sc]);
    let ann = Node::new(Role::Status);
    let mut s = Node::new(Role::ScrollView);
    s.set_children(vec![b1, b2, lbl]);
    s.add_action(Action::ScrollDown);
    let mut l = Node::new(Role::Label);
    l.set_bounds(Rect::new(0.0, 100.0, 200.0, 120.0));
    l.set_children(vec![tr]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("Hello");

    let mut state = IosTreeState::default();
    let init = state.apply_update(&full_tree(
        root,
        root,
        vec![
            (root, r),
            (ANNOUNCER, ann),
            (sc, s.clone()),
            (b1, button("One", Rect::new(0.0, 0.0, 80.0, 40.0))),
            (b2, button("Two", Rect::new(0.0, 50.0, 80.0, 90.0))),
            (lbl, l),
            (tr, run),
        ],
    ));
    assert!(init.changed);
    assert_eq!(state.stats.full_rebuilds, 1);
    assert_eq!(state.element_by_node(b1).unwrap().label.as_deref(), Some("One"));
    assert_eq!(state.element_by_node(lbl).unwrap().label.as_deref(), Some("Hello"));

    // 1. Announce-only: O(1), no rebuild, changed == false.
    let mut ann2 = Node::new(Role::Status);
    ann2.set_label("Saved");
    let o_ann = state.apply_update(&delta_update(
        root,
        vec![(ANNOUNCER, ann2)],
        UpdateKind::Incremental,
    ));
    assert_eq!(state.stats.full_rebuilds, 1);
    assert!(!o_ann.changed);
    assert_eq!(
        o_ann.notifications,
        vec![IosNotification::Announcement("Saved".to_owned())]
    );

    // 2. Focus-only between two emitted buttons.
    let o_foc = state.apply_update(&delta_update(b1, Vec::new(), UpdateKind::FocusOnly));
    assert_eq!(state.stats.full_rebuilds, 1);
    assert!(o_foc.changed);
    assert!(state.element_by_node(b1).unwrap().focused);
    assert_eq!(
        o_foc.notifications,
        vec![IosNotification::LayoutChanged { focus: Some(b1) }]
    );

    // 3. Scroll-offset-only update on ScrollView: O(1) no-op.
    s.set_scroll_y(48.0);
    let o_scr = state.apply_update(&delta_update(b1, vec![(sc, s)], UpdateKind::ScrolledOnly));
    assert_eq!(state.stats.full_rebuilds, 1);
    assert!(!o_scr.changed);
    assert!(o_scr.notifications.is_empty());

    // 4. Leaf button edit (label, toggled, bounds, custom action).
    let mut b2_new = button("Two!", Rect::new(4.0, 50.0, 84.0, 90.0));
    b2_new.set_toggled(Toggled::True);
    b2_new.add_action(Action::CustomAction);
    b2_new.set_custom_actions(vec![CustomAction {
        id: 7,
        description: "Inspect".to_owned(),
    }]);
    let o_btn = state.apply_update(&delta_update(b1, vec![(b2, b2_new)], UpdateKind::Incremental));
    assert_eq!(state.stats.full_rebuilds, 1);
    assert!(o_btn.changed);
    let el = state.element_by_node(b2).unwrap();
    assert_eq!(el.label.as_deref(), Some("Two!"));
    assert_eq!(el.value.as_deref(), Some("on"));
    assert_eq!(el.custom_actions.len(), 1);
    assert_eq!(el.custom_actions[0].id, 7);

    // 5. TextRun value edit updates parent Label in place.
    let mut run2 = Node::new(Role::TextRun);
    run2.set_value("World");
    let o_tr = state.apply_update(&delta_update(b1, vec![(tr, run2)], UpdateKind::Incremental));
    assert_eq!(state.stats.full_rebuilds, 1);
    assert!(o_tr.changed);
    assert_eq!(state.element_by_node(lbl).unwrap().label.as_deref(), Some("World"));

    // 6. Compare against a fresh full rebuild.
    let shared = state.shared.as_ref().unwrap().clone();
    let mut fresh = IosTreeState::default();
    let _ = fresh.sync_shared(shared, 1.0);
    assert_eq!(state.elements(), fresh.elements());
    assert_eq!(state.has_modal(), fresh.has_modal());

    // 7. `clear()` resets everything including index_by_node and scratch.
    state.clear();
    assert!(state.elements().is_empty());
    assert!(state.element_by_node(b1).is_none());
}

#[test]
fn labelled_by_clipped_empty_focus_and_live_region_fall_back_or_match_fresh() {
    let root = NodeId(1);
    let clip = NodeId(2);
    let off = NodeId(10);
    let src = NodeId(4);
    let dst = NodeId(5);
    let live = NodeId(6);

    let mut r = Node::new(Role::Window);
    r.set_children(vec![clip, src, dst, live]);
    let mut c = Node::new(Role::GenericContainer);
    c.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    c.set_clips_children();
    c.set_children(vec![off]);
    let o = button("Offscreen", Rect::new(500.0, 500.0, 540.0, 540.0));
    let mut s = Node::new(Role::Label);
    s.set_value("Src");
    s.set_bounds(Rect::new(0.0, 10.0, 50.0, 30.0));
    let mut d = button("", Rect::new(0.0, 40.0, 50.0, 60.0));
    d.clear_label();
    d.set_labelled_by(vec![src]);
    let mut lv = Node::new(Role::Label);
    lv.set_value("Idle");
    lv.set_live(Live::Polite);
    lv.set_bounds(Rect::new(0.0, 70.0, 50.0, 90.0));

    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(
            root,
            root,
            vec![
                (root, r),
                (clip, c),
                (off, o),
                (src, s),
                (dst, d),
                (live, lv),
            ],
        ),
        true,
    ));
    let mut state = IosTreeState::default();
    let _ = state.sync_shared(shared.clone(), 1.0);
    assert!(state.element_by_node(off).is_none());
    assert_eq!(state.element_by_node(dst).unwrap().label.as_deref(), Some("Src"));

    // Updating `src` referenced by `dst.labelled_by` triggers rebuild and updates `dst`.
    let before = state.stats.full_rebuilds;
    let mut sh = shared.clone();
    let _ = state.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        let mut s2 = Node::new(Role::Label);
        s2.set_value("Src2");
        s2.set_bounds(Rect::new(0.0, 10.0, 50.0, 30.0));
        tree.apply_update(delta_update(root, vec![(src, s2)], UpdateKind::Incremental), h);
    });
    assert_eq!(state.stats.full_rebuilds, before + 1);
    assert_eq!(state.element_by_node(dst).unwrap().label.as_deref(), Some("Src2"));

    // Live region label change emits Announcement in place.
    let before_live = state.stats.full_rebuilds;
    let out_live = state.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        let mut lv2 = Node::new(Role::Label);
        lv2.set_value("Busy");
        lv2.set_live(Live::Polite);
        lv2.set_bounds(Rect::new(0.0, 70.0, 50.0, 90.0));
        tree.apply_update(delta_update(root, vec![(live, lv2)], UpdateKind::Incremental), h);
    });
    assert_eq!(state.stats.full_rebuilds, before_live);
    assert!(out_live
        .notifications
        .contains(&IosNotification::Announcement("Busy".to_owned())));

    // Focusing clipped-out `off` reveals it; unfocusing hides it again.
    let _ = state.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_focus_only(off, h);
    });
    assert!(state.element_by_node(off).is_some());
    let _ = state.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_focus_only(root, h);
    });
    assert!(state.element_by_node(off).is_none());

    let mut fresh = IosTreeState::default();
    let _ = fresh.sync_shared(shared, 1.0);
    assert_eq!(state.elements(), fresh.elements());
    assert!(state.stats.incremental_updates >= 1);
}

#[test]
fn randomized_ios_deltas_match_full_rebuild_parity() {
    let mut seed = 0x517C_C1B7_2722_0A95u64;
    let mut next = || -> usize {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        (seed >> 32) as usize
    };
    let root = NodeId(1);
    let clip = NodeId(2);
    let ids = [NodeId(10), NodeId(11), NodeId(12), NodeId(13), NodeId(14), NodeId(15)];
    let mut r = Node::new(Role::Window);
    r.set_children(vec![ANNOUNCER, clip, NodeId(13), NodeId(14), NodeId(15)]);
    let mut c = Node::new(Role::GenericContainer);
    c.set_bounds(Rect::new(0.0, 0.0, 200.0, 200.0));
    c.set_clips_children();
    c.set_children(vec![NodeId(10), NodeId(11), NodeId(12)]);
    let mut nodes = vec![(root, r), (ANNOUNCER, Node::new(Role::Status)), (clip, c)];
    let mut cur: Vec<Node> = ids
        .iter()
        .enumerate()
        .map(|(i, _)| {
            if i % 2 == 0 {
                button(&format!("B{i}"), Rect::new(0.0, (i * 25) as f64, 80.0, (i * 25 + 20) as f64))
            } else {
                let mut l = Node::new(Role::Label);
                l.set_value(format!("L{i}"));
                l.set_bounds(Rect::new(0.0, (i * 25) as f64, 80.0, (i * 25 + 20) as f64));
                l
            }
        })
        .collect();
    for (&id, n) in ids.iter().zip(cur.iter()) {
        nodes.push((id, n.clone()));
    }

    let shared = SharedA11yTree::new(A11yTree::new(full_tree(root, root, nodes), true));
    let mut inc = IosTreeState::default();
    let mut ref_state = IosTreeState::default();
    let _ = inc.sync_shared(shared.clone(), 1.0);
    let _ = ref_state.sync_shared(shared.clone(), 1.0);
    let mut focus = root;

    for step in 0..100 {
        let op = next() % 5;
        let mut batch = Vec::new();
        match op {
            0 => focus = if next() % 3 == 0 { root } else { ids[next() % ids.len()] },
            1 => {
                let i = next() % ids.len();
                let n = &mut cur[i];
                if i % 2 == 0 {
                    n.set_label(format!("B{i}-{step}"));
                } else {
                    n.set_value(format!("L{i}-{step}"));
                }
                batch.push((ids[i], n.clone()));
            }
            2 => {
                let i = next() % ids.len();
                let n = &mut cur[i];
                let y = if next() % 4 == 0 { 400.0 } else { (next() % 120) as f64 };
                n.set_bounds(Rect::new(0.0, y, 80.0, y + 20.0));
                batch.push((ids[i], n.clone()));
            }
            3 => {
                let i = next() % ids.len();
                let n = &mut cur[i];
                if next() % 2 == 0 {
                    n.set_hidden();
                } else {
                    n.clear_hidden();
                }
                batch.push((ids[i], n.clone()));
            }
            _ => {
                let mut ann = Node::new(Role::Status);
                ann.set_label(format!("Say {step}"));
                batch.push((ANNOUNCER, ann));
            }
        }
        let mut sh = shared.clone();
        let o_inc = inc.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
            tree.apply_update(delta_update(focus, batch.clone(), UpdateKind::Incremental), h);
        });
        let o_ref = ref_state.sync_shared(shared.clone(), 1.0);
        assert_eq!(inc.elements(), ref_state.elements(), "step {step} op {op}: elements");
        assert_eq!(inc.has_modal(), ref_state.has_modal(), "step {step} op {op}: has_modal");
        assert_eq!(o_inc.changed, o_ref.changed, "step {step} op {op}: changed");
        assert_eq!(o_inc.notifications, o_ref.notifications, "step {step} op {op}: notifications");
    }
    assert!(inc.stats.incremental_updates > 40, "got {} incremental vs {} full", inc.stats.incremental_updates, inc.stats.full_rebuilds);
}

#[test]
fn empty_live_status_hidden_text_run_scrolled_only_live_and_deterministic_order() {
    let root = NodeId(1);
    let status = NodeId(2);
    let inner_lbl = NodeId(4);
    let host_lbl = NodeId(5);
    let hid_tr = NodeId(6);
    let live_a = NodeId(12);
    let live_b = NodeId(24);
    let desc_btn = NodeId(30);

    let mut r = Node::new(Role::Window);
    r.set_children(vec![status, host_lbl, live_b, live_a, desc_btn]);
    let mut st = Node::new(Role::Status);
    st.set_live(Live::Polite);
    st.set_children(vec![inner_lbl]);
    let mut il = Node::new(Role::Label);
    il.set_value("");
    let mut hl = Node::new(Role::Label);
    hl.set_children(vec![hid_tr]);
    let mut tr = Node::new(Role::TextRun);
    tr.set_hidden();
    tr.set_value("Old");
    let mut la = Node::new(Role::Label);
    la.set_value("A0");
    la.set_live(Live::Polite);
    let mut lb = Node::new(Role::Label);
    lb.set_value("B0");
    lb.set_live(Live::Polite);
    let mut db = button("Go", Rect::new(0.0, 0.0, 40.0, 20.0));
    db.set_description("Old hint");

    let shared = SharedA11yTree::new(A11yTree::new(
        full_tree(
            root,
            root,
            vec![
                (root, r),
                (status, st),
                (inner_lbl, il.clone()),
                (host_lbl, hl),
                (hid_tr, tr.clone()),
                (live_a, la.clone()),
                (live_b, lb.clone()),
                (desc_btn, db.clone()),
            ],
        ),
        true,
    ));
    let mut inc = IosTreeState::default();
    let mut ref_state = IosTreeState::default();
    let _ = inc.sync_shared(shared.clone(), 1.0);
    let _ = ref_state.sync_shared(shared.clone(), 1.0);
    assert_eq!(inc.element_by_node(host_lbl).unwrap().label.as_deref(), Some("Old"));

    // 1. Empty Live::Polite status whose non-interactive Label becomes "Saved" announces it.
    il.set_value("Saved");
    let mut sh = shared.clone();
    let o1 = inc.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_update(delta_update(root, vec![(inner_lbl, il.clone())], UpdateKind::Incremental), h);
    });
    let r1 = ref_state.sync_shared(shared.clone(), 1.0);
    assert_eq!(o1, r1);
    assert!(o1.notifications.contains(&IosNotification::Announcement("Saved".to_owned())));

    // 2. Hidden TextRun update refreshes parent Label.
    tr.set_value("New");
    let before_tr = inc.stats.full_rebuilds;
    let o2 = inc.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_update(delta_update(root, vec![(hid_tr, tr.clone())], UpdateKind::Incremental), h);
    });
    let r2 = ref_state.sync_shared(shared.clone(), 1.0);
    assert_eq!(inc.stats.full_rebuilds, before_tr);
    assert_eq!(o2, r2);
    assert_eq!(inc.element_by_node(host_lbl).unwrap().label.as_deref(), Some("New"));

    // 3. Two live regions updated together emit announcements in deterministic NodeId order.
    la.set_value("A1");
    lb.set_value("B1");
    let o3 = inc.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_update(
            delta_update(root, vec![(live_b, lb.clone()), (live_a, la.clone())], UpdateKind::Incremental),
            h,
        );
    });
    let r3 = ref_state.sync_shared(shared.clone(), 1.0);
    assert_eq!(o3, r3);
    assert_eq!(
        &o3.notifications[..2],
        &[
            IosNotification::Announcement("A1".to_owned()),
            IosNotification::Announcement("B1".to_owned()),
        ]
    );

    // 4. ScrolledOnly changing live (Polite -> Off) and description triggers exact parity.
    la.set_live(Live::Off);
    db.set_description("New hint");
    let before_sc = inc.stats.full_rebuilds;
    let o4 = inc.apply_shared_delta(&mut sh, 1.0, &mut |tree, h| {
        tree.apply_update(
            delta_update(root, vec![(live_a, la.clone()), (desc_btn, db.clone())], UpdateKind::ScrolledOnly),
            h,
        );
    });
    let r4 = ref_state.sync_shared(shared.clone(), 1.0);
    assert_eq!(inc.stats.full_rebuilds, before_sc + 1);
    assert_eq!(o4, r4);
    assert_eq!(inc.element_by_node(desc_btn).unwrap().hint.as_deref(), Some("New hint"));
    assert_eq!(inc.elements(), ref_state.elements());
}

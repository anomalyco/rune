//! Unit tests for [`IosTreeState::hit_test`].

use rune_a11y::{
    A11yTree, Action, Affine, Node, NodeId, Rect, Role, SharedA11yTree, TreeId, TreeInfo,
    TreeUpdate, UpdateKind,
};

use super::IosTreeState;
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

fn button(label: &str, bounds: Rect) -> Node {
    let mut n = Node::new(Role::Button);
    n.set_label(label);
    n.set_bounds(bounds);
    n.add_action(Action::Click);
    n.add_action(Action::Focus);
    n
}

fn window(bounds: Rect, children: Vec<NodeId>) -> Node {
    let mut n = Node::new(Role::Window);
    n.set_bounds(bounds);
    n.set_children(children);
    n
}

#[test]
fn overlapping_siblings_return_topmost_and_preserve_reading_order() {
    let root = NodeId(1);
    let covered = NodeId(10);
    let top = NodeId(11);
    let mut state = IosTreeState::default();
    state.apply_update(&full_tree(
        root,
        root,
        vec![
            (root, window(Rect::new(0.0, 0.0, 393.0, 852.0), vec![covered, top])),
            (covered, button("Covered", Rect::new(40.0, 300.0, 240.0, 500.0))),
            (top, button("Top", Rect::new(40.0, 440.0, 240.0, 500.0))),
        ],
    ));

    // Reading order stays unchanged for linear VoiceOver swiping.
    let ids: Vec<NodeId> = state.elements().iter().map(|e| e.node_id).collect();
    assert_eq!(ids, vec![covered, top]);

    // Overlap hits the later (topmost) element; uncovered region still hits `covered`.
    assert_eq!(state.hit_test(140.0, 470.0), Some(top));
    assert_eq!(state.hit_test(140.0, 350.0), Some(covered));
    // Half-open bounds: top-left included, bottom-right excluded.
    assert_eq!(state.hit_test(40.0, 440.0), Some(top));
    assert_eq!(state.hit_test(240.0, 470.0), None);
    assert_eq!(state.hit_test(140.0, 500.0), None);
    // Empty space and non-finite coordinates return `None`.
    assert_eq!(state.hit_test(10.0, 10.0), None);
    assert_eq!(state.hit_test(f64::NAN, 470.0), None);
    assert_eq!(state.hit_test(140.0, f64::INFINITY), None);
    assert_eq!(state.hit_test(f64::NEG_INFINITY, 0.0), None);
}

#[test]
fn tab_bar_over_labelled_scroll_view_and_clipped_focused_child() {
    let root = NodeId(1);
    let scroll = NodeId(10);
    let visible_card = NodeId(11);
    let offscreen_focused = NodeId(12);
    let tab_bar = NodeId(20);
    let explore = NodeId(21);

    let mut scroll_node = Node::new(Role::ScrollView);
    scroll_node.set_label("Feed");
    scroll_node.set_bounds(Rect::new(0.0, 0.0, 393.0, 852.0));
    scroll_node.set_clips_children();
    scroll_node.set_children(vec![visible_card, offscreen_focused]);

    let mut bar_node = Node::new(Role::TabList);
    bar_node.set_label("Tabs");
    bar_node.set_bounds(Rect::new(0.0, 780.0, 393.0, 852.0));
    bar_node.set_children(vec![explore]);

    let mut state = IosTreeState::default();
    state.apply_update(&full_tree(
        root,
        offscreen_focused,
        vec![
            (root, window(Rect::new(0.0, 0.0, 393.0, 852.0), vec![scroll, tab_bar])),
            (scroll, scroll_node),
            (visible_card, button("Card", Rect::new(0.0, 700.0, 393.0, 840.0))),
            (offscreen_focused, button("Offscreen", Rect::new(0.0, 900.0, 393.0, 980.0))),
            (tab_bar, bar_node),
            (explore, button("Explore", Rect::new(100.0, 780.0, 200.0, 852.0))),
        ],
    ));

    // Semantic groups are not returned directly; `Explore` beats the card scrolled behind it.
    assert_eq!(state.hit_test(150.0, 810.0), Some(explore));
    // Uncovered part of the card hits `visible_card`, not the offscreen focused node whose
    // fallback frame equals the scroll clip.
    assert_eq!(state.hit_test(150.0, 740.0), Some(visible_card));
    // Empty area of the scroll view is not swallowed by `offscreen_focused` or the group.
    assert_eq!(state.hit_test(150.0, 200.0), None);
    // Point outside the scroll view's clip cannot hit `offscreen_focused`.
    assert_eq!(state.hit_test(150.0, 940.0), None);
}

#[test]
fn inline_link_beats_enclosing_paragraph_and_hidden_or_announcer_are_skipped() {
    let root = NodeId(1);
    let para = NodeId(10);
    let link = NodeId(11);
    let hidden_overlay = NodeId(12);

    let mut para_node = Node::new(Role::Paragraph);
    para_node.set_value("Read the docs");
    para_node.set_bounds(Rect::new(10.0, 10.0, 210.0, 40.0));
    para_node.set_children(vec![link]);

    let mut link_node = Node::new(Role::Link);
    link_node.set_label("docs");
    link_node.set_bounds(Rect::new(120.0, 10.0, 180.0, 40.0));
    link_node.add_action(Action::Click);

    let mut hidden_node = button("Hidden", Rect::new(0.0, 0.0, 300.0, 100.0));
    hidden_node.set_hidden();

    let mut announcer = Node::new(Role::Label);
    announcer.set_label("Saved");
    announcer.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));

    let mut state = IosTreeState::default();
    state.apply_update(&full_tree(
        root,
        root,
        vec![
            (root, window(Rect::new(0.0, 0.0, 300.0, 100.0), vec![para, hidden_overlay, ANNOUNCER])),
            (para, para_node),
            (link, link_node),
            (hidden_overlay, hidden_node),
            (ANNOUNCER, announcer),
        ],
    ));

    assert_eq!(state.hit_test(150.0, 25.0), Some(link));
    assert_eq!(state.hit_test(40.0, 25.0), Some(para));
}

#[test]
fn respects_zoom_and_child_transform_while_ignoring_root_device_scale() {
    let root = NodeId(1);
    let container = NodeId(10);
    let btn = NodeId(11);

    let mut root_node = window(Rect::new(0.0, 0.0, 400.0, 400.0), vec![container]);
    // Root transform carries device pixel scale (3x Retina), which iOS points skip.
    root_node.set_transform(Affine::scale(3.0));

    let mut container_node = Node::new(Role::GenericContainer);
    container_node.set_transform(Affine::translate((50.0, 100.0)));
    container_node.set_children(vec![btn]);

    let update = full_tree(
        root,
        root,
        vec![
            (root, root_node),
            (container, container_node),
            (btn, button("Go", Rect::new(0.0, 0.0, 40.0, 20.0))),
        ],
    );
    let shared = SharedA11yTree::new(A11yTree::new(update, true));
    let mut state = IosTreeState::default();
    let _ = state.sync_shared(shared, 2.0);

    // View-space rect is (50..90, 100..120) * zoom 2.0 = (100..180, 200..240).
    assert_eq!(state.hit_test(140.0, 220.0), Some(btn));
    assert_eq!(state.hit_test(70.0, 110.0), None);
}

#[test]
fn delta_bounds_update_moves_overlay_hit_target() {
    let root = NodeId(1);
    let covered = NodeId(10);
    let top = NodeId(11);
    let mut state = IosTreeState::default();
    state.apply_update(&full_tree(
        root,
        root,
        vec![
            (root, window(Rect::new(0.0, 0.0, 300.0, 300.0), vec![covered, top])),
            (covered, button("Covered", Rect::new(0.0, 0.0, 100.0, 100.0))),
            (top, button("Top", Rect::new(0.0, 0.0, 100.0, 100.0))),
        ],
    ));
    assert_eq!(state.hit_test(50.0, 50.0), Some(top));

    state.apply_update(&TreeUpdate {
        nodes: vec![(top, button("Top", Rect::new(150.0, 0.0, 250.0, 100.0)))],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: root,
        kind: UpdateKind::Incremental,
    });
    assert_eq!(state.hit_test(50.0, 50.0), Some(covered));
    assert_eq!(state.hit_test(200.0, 50.0), Some(top));
}

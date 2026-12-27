//! Host-runnable snapshot tests for Android `AccessibilityNodeInfo` boolean flags and actions.

#![forbid(unsafe_code)]

use crate::geometry::{Affine, Rect};
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{Action, Role};
use crate::tree::A11yTree;

use super::node::{BOOL_PROP_METHODS, NodeInfoSnapshot, NodeWrapper};
use super::util::{NodeIdMap, is_android_exposed};

fn bool_prop(snap: &NodeInfoSnapshot, method: &core::ffi::CStr) -> Option<bool> {
    BOOL_PROP_METHODS
        .iter()
        .zip(snap.bool_props)
        .find_map(|(name, value)| (*name == method).then_some(value))
}

#[test]
fn snapshot_sets_clickable_flag_matching_action_click() {
    let root_id = NodeId(0);
    let btn_id = NodeId(1);
    let disabled_click_id = NodeId(2);
    let disabled_plain_id = NodeId(3);
    let label_id = NodeId(4);
    let focusable_id = NodeId(5);
    let focused_id = NodeId(6);
    let slider_id = NodeId(7);
    let scroll_id = NodeId(8);

    let mut root = Node::new(Role::RootWebArea);
    root.set_children([
        btn_id,
        disabled_click_id,
        disabled_plain_id,
        label_id,
        focusable_id,
        focused_id,
        slider_id,
        scroll_id,
    ]);

    let mut btn = Node::new(Role::Button);
    btn.set_label("Save");
    btn.add_action(Action::Click);

    let mut disabled_click = Node::new(Role::Button);
    disabled_click.set_label("Disabled Clickable");
    disabled_click.set_disabled();
    disabled_click.add_action(Action::Click);

    let mut disabled_plain = Node::new(Role::Button);
    disabled_plain.set_label("Disabled Plain");
    disabled_plain.set_disabled();

    let mut label = Node::new(Role::Label);
    label.set_label("Static text");

    let mut focusable = Node::new(Role::Button);
    focusable.set_label("Focusable");
    focusable.add_action(Action::Focus);

    let mut focused = Node::new(Role::Button);
    focused.set_label("Focused");
    focused.add_action(Action::Focus);

    let mut slider = Node::new(Role::Slider);
    slider.set_label("Volume");
    slider.add_action(Action::Focus);
    slider.add_action(Action::Increment);
    slider.add_action(Action::Decrement);

    let mut scroll = Node::new(Role::ScrollView);
    scroll.add_action(Action::Focus);

    let update = TreeUpdate {
        nodes: vec![
            (root_id, root),
            (btn_id, btn),
            (disabled_click_id, disabled_click),
            (disabled_plain_id, disabled_plain),
            (label_id, label),
            (focusable_id, focusable),
            (focused_id, focused),
            (slider_id, slider),
            (scroll_id, scroll),
        ],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: focused_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(update, true);
    let mut id_map = NodeIdMap::default();
    let snapshot = |id: NodeId, map: &mut NodeIdMap| -> NodeInfoSnapshot {
        let node = tree.node_by_id(id).expect("node present");
        NodeWrapper(&node).snapshot_node_info(map)
    };

    let cases = [
        (btn_id, true, true, "enabled button with Action::Click"),
        (
            disabled_click_id,
            true,
            false,
            "disabled button still exposing Action::Click",
        ),
        (
            disabled_plain_id,
            false,
            false,
            "disabled button without Action::Click",
        ),
        (label_id, false, true, "plain static label"),
        (
            focusable_id,
            true,
            true,
            "unfocused focusable non-range node",
        ),
        (
            focused_id,
            false,
            true,
            "already-focused node without Action::Click",
        ),
        (slider_id, false, true, "focusable range control"),
        (
            scroll_id,
            false,
            true,
            "scroll view excluded from focusability",
        ),
    ];

    for (id, want_clickable, want_enabled, desc) in cases {
        let snap = snapshot(id, &mut id_map);
        assert_eq!(snap.add_click, want_clickable, "{desc}: add_click");
        assert_eq!(
            bool_prop(&snap, c"setClickable"),
            Some(want_clickable),
            "{desc}: setClickable"
        );
        assert_eq!(
            bool_prop(&snap, c"setEnabled"),
            Some(want_enabled),
            "{desc}: setEnabled"
        );
        assert_eq!(
            bool_prop(&snap, c"setVisibleToUser"),
            Some(true),
            "{desc}: unbounded node defaults visible"
        );
        assert_eq!(snap.bounds, None, "{desc}: unbounded node omits bounds");
    }
}

#[test]
fn snapshot_clips_bounds_to_scroll_view_and_marks_offscreen_buffer_not_visible() {
    let root_id = NodeId(0);
    let scroll_id = NodeId(1);
    let wrapper_id = NodeId(2);
    let buf_above_id = NodeId(3);
    let top_partial_id = NodeId(4);
    let mid_full_id = NodeId(5);
    let bot_partial_id = NodeId(6);
    let buf_below_id = NodeId(7);
    let footer_id = NodeId(8);
    let unbounded_id = NodeId(9);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 1080.0, 2400.0));
    root.set_children([scroll_id, footer_id, unbounded_id]);

    // Scroll view scrolled down by 500 px: viewport in root space is [0, 200, 1080, 2221].
    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_clips_children();
    scroll.set_transform(Affine::translate((0.0, -500.0)));
    scroll.set_bounds(Rect::new(0.0, 700.0, 1080.0, 2721.0));
    scroll.set_children([wrapper_id]);

    let mut wrapper = Node::new(Role::GenericContainer);
    wrapper.set_children([
        buf_above_id,
        top_partial_id,
        mid_full_id,
        bot_partial_id,
        buf_below_id,
    ]);

    let btn = |y0: f64, y1: f64| {
        let mut n = Node::new(Role::Button);
        n.set_bounds(Rect::new(20.0, y0, 520.0, y1));
        n.add_action(Action::Click);
        n
    };

    // Content coords (subtract 500 for root/screen coords):
    // buf_above:   [20,   500, 520,   700] -> screen [20,    0, 520,  200] (completely above 200)
    // top_partial: [20,   600, 520,   900] -> screen [20,  100, 520,  400] (straddles top edge 200)
    // mid_full:    [20,  1000, 520,  1300] -> screen [20,  500, 520,  800] (fully inside)
    // bot_partial: [20,  2600, 520,  2900] -> screen [20, 2100, 520, 2400] (runs under footer at 2221)
    // buf_below:   [20,  2900, 520,  3100] -> screen [20, 2400, 520, 2600] (completely below 2221)
    let mut footer = Node::new(Role::Button);
    footer.set_bounds(Rect::new(0.0, 2221.0, 1080.0, 2400.0));
    footer.add_action(Action::Click);

    let unbounded = Node::new(Role::Label);

    let update = TreeUpdate {
        nodes: vec![
            (root_id, root),
            (scroll_id, scroll),
            (wrapper_id, wrapper),
            (buf_above_id, btn(500.0, 700.0)),
            (top_partial_id, btn(600.0, 900.0)),
            (mid_full_id, btn(1000.0, 1300.0)),
            (bot_partial_id, btn(2600.0, 2900.0)),
            (buf_below_id, btn(2900.0, 3100.0)),
            (footer_id, footer),
            (unbounded_id, unbounded),
        ],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: root_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(update, true);
    let mut id_map = NodeIdMap::default();
    let snap = |id: NodeId, map: &mut NodeIdMap| {
        let node = tree.node_by_id(id).expect("node present");
        NodeWrapper(&node).snapshot_node_info(map)
    };

    // Partially clipped bottom tile stops at scroll view bottom (2221) instead of running into footer.
    let bot = snap(bot_partial_id, &mut id_map);
    assert_eq!(
        bot.bounds,
        Some((Rect::new(20.0, 2100.0, 520.0, 2221.0), Some([20, 1900, 520, 2021]))),
    );
    assert_eq!(bool_prop(&bot, c"setVisibleToUser"), Some(true));
    assert_eq!(
        NodeWrapper(&tree.node_by_id(bot_partial_id).unwrap()).bounds_in_parent(),
        Some([20, 1900, 520, 2021]),
    );

    // Partially clipped top tile starts at scroll view top (200).
    let top = snap(top_partial_id, &mut id_map);
    assert_eq!(
        top.bounds,
        Some((Rect::new(20.0, 200.0, 520.0, 400.0), Some([20, 0, 520, 200]))),
    );
    assert_eq!(bool_prop(&top, c"setVisibleToUser"), Some(true));

    // Fully visible item keeps its unclipped bounds.
    let mid = snap(mid_full_id, &mut id_map);
    assert_eq!(
        mid.bounds,
        Some((Rect::new(20.0, 500.0, 520.0, 800.0), Some([20, 300, 520, 600]))),
    );
    assert_eq!(bool_prop(&mid, c"setVisibleToUser"), Some(true));

    // One-item scroll buffer above and below remains exposed in the tree, but reports not visible
    // to the user and omits screen bounds rather than placing an empty box on the scroll edge.
    for (id, label) in [(buf_above_id, "buffer above"), (buf_below_id, "buffer below")] {
        let node = tree.node_by_id(id).unwrap();
        assert!(is_android_exposed(&node), "{label} stays in 1-item scroll buffer");
        let s = NodeWrapper(&node).snapshot_node_info(&mut id_map);
        assert_eq!(s.bounds, None, "{label} omits screen bounds");
        assert_eq!(
            bool_prop(&s, c"setVisibleToUser"),
            Some(false),
            "{label} marked not visible to user"
        );
        assert_eq!(NodeWrapper(&node).bounds_in_parent(), None, "{label} bounds_in_parent");
    }

    // Sibling footer outside the scroll view keeps its full bounds.
    let f = snap(footer_id, &mut id_map);
    assert_eq!(
        f.bounds,
        Some((Rect::new(0.0, 2221.0, 1080.0, 2400.0), Some([0, 2221, 1080, 2400]))),
    );
    assert_eq!(bool_prop(&f, c"setVisibleToUser"), Some(true));

    // Unbounded node inside bounded root still omits bounds (never inherits root's rect) and stays visible.
    let u = snap(unbounded_id, &mut id_map);
    assert_eq!(u.bounds, None);
    assert_eq!(bool_prop(&u, c"setVisibleToUser"), Some(true));
}

#[test]
fn snapshot_clips_nested_clipping_ancestors_and_root_bounds() {
    let root_id = NodeId(0);
    let outer_id = NodeId(1);
    let inner_id = NodeId(2);
    let tile_id = NodeId(3);
    let overflow_root_id = NodeId(4);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 500.0, 600.0));
    root.set_children([outer_id, overflow_root_id]);

    let mut outer = Node::new(Role::ScrollView);
    outer.set_clips_children();
    outer.set_bounds(Rect::new(50.0, 100.0, 400.0, 500.0));
    outer.set_children([inner_id]);

    let mut inner = Node::new(Role::ScrollView);
    inner.set_clips_children();
    inner.set_bounds(Rect::new(20.0, 150.0, 450.0, 550.0));
    inner.set_children([tile_id]);

    // Tile extends beyond both `inner` (top/bottom) and `outer` (left/right/bottom):
    // intersection of tile [0, 120, 460, 560], inner [20, 150, 450, 550], outer [50, 100, 400, 500]
    // is [50, 150, 400, 500].
    let mut tile = Node::new(Role::Button);
    tile.set_bounds(Rect::new(0.0, 120.0, 460.0, 560.0));

    // Direct child extending past root bounds is clipped to root [0, 0, 500, 600].
    let mut overflow_root = Node::new(Role::Button);
    overflow_root.set_bounds(Rect::new(400.0, 550.0, 600.0, 700.0));

    let update = TreeUpdate {
        nodes: vec![
            (root_id, root),
            (outer_id, outer),
            (inner_id, inner),
            (tile_id, tile),
            (overflow_root_id, overflow_root),
        ],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: root_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(update, true);
    let mut id_map = NodeIdMap::default();

    let tile_snap = NodeWrapper(&tree.node_by_id(tile_id).unwrap()).snapshot_node_info(&mut id_map);
    assert_eq!(
        tile_snap.bounds,
        Some((Rect::new(50.0, 150.0, 400.0, 500.0), Some([30, 0, 380, 350]))),
    );
    assert_eq!(bool_prop(&tile_snap, c"setVisibleToUser"), Some(true));

    let over_snap =
        NodeWrapper(&tree.node_by_id(overflow_root_id).unwrap()).snapshot_node_info(&mut id_map);
    assert_eq!(
        over_snap.bounds,
        Some((Rect::new(400.0, 550.0, 500.0, 600.0), Some([400, 550, 500, 600]))),
    );
    assert_eq!(bool_prop(&over_snap, c"setVisibleToUser"), Some(true));
}

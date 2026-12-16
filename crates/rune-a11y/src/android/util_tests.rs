//! Host-runnable unit tests for the Android TalkBack bridge (`NodeIdMap`, `Range`, UTF-16 text
//! diffs, `NodeWrapper`, and `Adapter` state/action/long-text/hover transitions).

#![forbid(unsafe_code)]

use crate::geometry::Rect;
use crate::long_text::long_text_selection;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{
    Action, ActionData, ActionHandler, ActionRequest, ActivationHandler, Role, TextPosition,
    TextSelection,
};
use crate::tree::A11yTree;

use super::action::PlatformAction;
use super::adapter::Adapter;
use super::event::{QueuedEvent, text_change_diff};
use super::node::NodeWrapper;
use super::util::{
    ACTION_ACCESSIBILITY_FOCUS, ACTION_CLEAR_ACCESSIBILITY_FOCUS, ACTION_CLICK,
    ACTION_SCROLL_FORWARD, EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
    EVENT_VIEW_ACCESSIBILITY_FOCUSED, EVENT_VIEW_CLICKED, EVENT_VIEW_HOVER_ENTER,
    EVENT_VIEW_HOVER_EXIT, HOST_VIEW_ID, MOTION_ACTION_HOVER_ENTER, MOTION_ACTION_HOVER_EXIT,
    MOTION_ACTION_HOVER_MOVE, MOVEMENT_GRANULARITY_CHARACTER, MOVEMENT_GRANULARITY_WORD,
    NodeIdMap, RANGE_TYPE_FLOAT, RANGE_TYPE_INT, Range, UNDEFINED_ITEM_ID,
};

struct StaticActivation(Option<TreeUpdate>);
impl ActivationHandler for StaticActivation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.take()
    }
}

#[derive(Default)]
struct RecordingActions(Vec<ActionRequest>);
impl ActionHandler for RecordingActions {
    fn do_action(&mut self, request: ActionRequest) {
        self.0.push(request);
    }
}

#[test]
fn node_id_map_bidirectional_and_pruning() {
    let mut map = NodeIdMap::default();
    let n1 = NodeId(10);
    let n2 = NodeId(20);
    let j1 = map.get_or_create_for_id(n1);
    let j2 = map.get_or_create_for_id(n2);
    assert_ne!(j1, j2);
    assert!(j1 >= 0 && j1 != HOST_VIEW_ID);
    assert!(j2 >= 0 && j2 != HOST_VIEW_ID);
    assert_eq!(map.get(j1), Some(n1));
    assert_eq!(map.get(j2), Some(n2));
    assert_eq!(map.get_java_id(n1), Some(j1));
    assert_eq!(map.get_or_create_for_id(n1), j1);
    assert_eq!(map.len(), 2);

    assert_eq!(map.remove(n1), Some(j1));
    assert_eq!(map.get(j1), None);
    assert_eq!(map.get_java_id(n1), None);
    assert_eq!(map.remove(n1), None);
    assert_eq!(map.len(), 1);
    assert_eq!(map.get(j2), Some(n2));
}

#[test]
fn node_id_map_avoids_host_view_id_and_wraps_without_collision() {
    let mut map = NodeIdMap::default();
    map.set_next_id_for_test(HOST_VIEW_ID);
    let j0 = map.get_or_create_for_id(NodeId(1));
    assert_eq!(j0, 0);
    assert_ne!(j0, HOST_VIEW_ID);

    // i32::MAX - 1 is valid; next allocation wraps past reserved UNDEFINED_ITEM_ID (i32::MAX),
    // skips live 0, and picks 1.
    map.set_next_id_for_test(UNDEFINED_ITEM_ID - 1);
    let j_near_max = map.get_or_create_for_id(NodeId(2));
    assert_eq!(j_near_max, UNDEFINED_ITEM_ID - 1);
    let j_wrapped = map.get_or_create_for_id(NodeId(3));
    assert_eq!(j_wrapped, 1);

    // Even if next_java_id starts directly on UNDEFINED_ITEM_ID (i32::MAX), it is never issued.
    map.set_next_id_for_test(UNDEFINED_ITEM_ID);
    let j_skip = map.get_or_create_for_id(NodeId(4));
    assert_eq!(j_skip, 2);
    assert_ne!(j_skip, UNDEFINED_ITEM_ID);
    assert_eq!(map.get(0), Some(NodeId(1)));
    assert_eq!(map.get(UNDEFINED_ITEM_ID - 1), Some(NodeId(2)));
    assert_eq!(map.get(1), Some(NodeId(3)));
    assert_eq!(map.get(2), Some(NodeId(4)));
    assert_eq!(map.get(UNDEFINED_ITEM_ID), None);
}

#[test]
fn range_type_and_item_index() {
    let r_int = Range {
        current: 50.0,
        min: 0.0,
        max: 100.0,
        step: Some(5.0),
    };
    assert_eq!(r_int.range_type(), RANGE_TYPE_INT);
    assert_eq!(r_int.current_item_index(), 50);

    let r_float = Range {
        current: 2.5,
        min: 0.0,
        max: 10.0,
        step: Some(0.5),
    };
    assert_eq!(r_float.range_type(), RANGE_TYPE_FLOAT);
    assert_eq!(r_float.current_item_index(), 25);
}

#[test]
fn utf16_text_change_diff_handles_ascii_and_emoji() {
    assert_eq!(text_change_diff("hello", "hello"), None);
    assert_eq!(text_change_diff("abc", "abcd"), Some((3, 0, 1)));
    assert_eq!(text_change_diff("abcd", "ab"), Some((2, 2, 0)));
    assert_eq!(text_change_diff("ab", "axb"), Some((1, 0, 1)));
    // Rocket emoji is 2 UTF-16 code units.
    assert_eq!(text_change_diff("a🚀b", "a✨b"), Some((1, 2, 1)));
}

#[test]
fn adapter_node_id_lookup_and_pruning_on_virtual_scroll() {
    let root_id = NodeId(1);
    let row_a = NodeId(2);
    let row_b = NodeId(3);
    let row_c = NodeId(4);

    let mut root = Node::new(Role::Window);
    root.set_children(vec![row_a, row_b]);
    let mut a = Node::new(Role::Button);
    a.set_label("Row A");
    a.add_action(Action::Click);
    let mut b = Node::new(Role::Button);
    b.set_label("Row B");

    let initial = TreeUpdate {
        nodes: vec![(root_id, root), (row_a, a), (row_b, b)],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: root_id,
        kind: UpdateKind::Full,
    };

    let mut adapter = Adapter::default();
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), None);

    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), Some(root_id));

    let vvid_a = adapter.register_virtual_view_for_test(row_a);
    let vvid_b = adapter.register_virtual_view_for_test(row_b);
    assert_eq!(adapter.node_id_for_virtual_view(vvid_a), Some(row_a));
    assert_eq!(adapter.node_id_for_virtual_view(vvid_b), Some(row_b));
    assert_eq!(adapter.mapped_node_count(), 2);

    // Focus row_a for TalkBack and verify click action dispatches to exact NodeId.
    let mut actions = RecordingActions::default();
    let focus_ev = adapter
        .perform_action(
            &mut actions,
            vvid_a,
            &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS),
        )
        .expect("a11y focus handled");
    assert!(focus_ev.events().iter().any(|e| matches!(
        e,
        QueuedEvent::Simple {
            virtual_view_id,
            event_type
        } if *virtual_view_id == vvid_a && *event_type == EVENT_VIEW_ACCESSIBILITY_FOCUSED
    )));
    let click_ev = adapter
        .perform_action(&mut actions, vvid_a, &PlatformAction::simple(ACTION_CLICK))
        .expect("click handled");
    assert_eq!(actions.0.len(), 1);
    assert_eq!(actions.0[0].action, Action::Click);
    assert_eq!(actions.0[0].target_node, row_a);
    assert!(click_ev.events().iter().any(|e| matches!(
        e,
        QueuedEvent::Simple {
            virtual_view_id,
            event_type
        } if *virtual_view_id == vvid_a && *event_type == EVENT_VIEW_CLICKED
    )));

    // Scroll virtual list: remove row_a, keep row_b, add row_c -> row_a must be pruned!
    let mut root2 = Node::new(Role::Window);
    root2.set_children(vec![row_b, row_c]);
    let mut c = Node::new(Role::Button);
    c.set_label("Row C");
    let scroll_update = TreeUpdate {
        nodes: vec![(root_id, root2), (row_c, c)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: root_id,
        kind: UpdateKind::Incremental,
    };
    let _ev = adapter.update_if_active(|| scroll_update);
    assert_eq!(adapter.node_id_for_virtual_view(vvid_a), None);
    assert_eq!(adapter.node_id_for_virtual_view(vvid_b), Some(row_b));
    assert_eq!(adapter.mapped_node_count(), 1);

    // Clearing accessibility focus on remaining node works cleanly.
    let clear_ev = adapter
        .perform_action(
            &mut actions,
            vvid_b,
            &PlatformAction::simple(ACTION_CLEAR_ACCESSIBILITY_FOCUS),
        )
        .expect("clear focus handled");
    assert!(clear_ev.events().iter().any(|e| matches!(
        e,
        QueuedEvent::Simple {
            virtual_view_id,
            event_type
        } if *virtual_view_id == vvid_b && *event_type == EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED
    )));
}

#[test]
fn adapter_long_text_selection_and_traversal() {
    let root_id = NodeId(1);
    let field_id = NodeId(2);
    let content = "hello world\nsecond line";

    let mut root = Node::new(Role::Window);
    root.set_children(vec![field_id]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(content);
    field.set_text_selection(long_text_selection(field_id, 0, 0));
    field.add_action(Action::SetTextSelection);

    let initial = TreeUpdate {
        nodes: vec![(root_id, root), (field_id, field)],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: field_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(initial.clone(), true);
    let field_ref = tree.node_by_id(field_id).unwrap();
    let wrapper = NodeWrapper(&field_ref);
    assert!(wrapper.supports_text_navigation());
    assert_eq!(wrapper.text().as_deref(), Some(content));
    assert_eq!(wrapper.text_selection(), Some((0, 0)));
    assert_eq!(wrapper.class_name(), "android.widget.EditText");

    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    let vvid = adapter.register_virtual_view_for_test(field_id);
    let mut actions = RecordingActions::default();

    // Traverse forward by word ("hello ").
    let ev = adapter
        .perform_action(
            &mut actions,
            vvid,
            &PlatformAction::traverse_text(MOVEMENT_GRANULARITY_WORD, true, false),
        )
        .expect("word traverse handled");
    assert!(ev.events().iter().any(|e| matches!(
        e,
        QueuedEvent::TextTraversed {
            virtual_view_id,
            granularity,
            forward: true,
            segment_start: 0,
            segment_end: 6,
        } if *virtual_view_id == vvid && *granularity == MOVEMENT_GRANULARITY_WORD
    )));
    assert_eq!(
        actions.0.last().and_then(|r| r.data.as_ref()),
        Some(&ActionData::SetTextSelection(long_text_selection(field_id, 6, 6)))
    );

    // Explicit SetTextSelection + CollapseTextSelection on long_text.
    let _ev = adapter
        .perform_action(&mut actions, vvid, &PlatformAction::set_text_selection(0, 5))
        .expect("set selection handled");
    assert_eq!(
        actions.0.last().and_then(|r| r.data.as_ref()),
        Some(&ActionData::SetTextSelection(long_text_selection(field_id, 0, 5)))
    );
    let _ev = adapter
        .perform_action(&mut actions, vvid, &PlatformAction::collapse_text_selection())
        .expect("collapse selection handled");
    assert_eq!(
        actions.0.last().and_then(|r| r.data.as_ref()),
        Some(&ActionData::SetTextSelection(long_text_selection(field_id, 5, 5)))
    );
}

#[test]
fn adapter_text_runs_and_hover_and_slider() {
    let root_id = NodeId(1);
    let input_id = NodeId(2);
    let run_id = NodeId(3);
    let slider_id = NodeId(4);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 400.0));
    root.set_children(vec![input_id, slider_id]);

    let mut input = Node::new(Role::TextInput);
    input.set_bounds(Rect::new(0.0, 0.0, 200.0, 50.0));
    input.set_children(vec![run_id]);
    input.add_action(Action::SetTextSelection);
    input.set_text_selection(TextSelection {
        anchor: TextPosition { node: run_id, character_index: 0 },
        focus: TextPosition { node: run_id, character_index: 0 },
    });

    let mut run = Node::new(Role::TextRun);
    run.set_value("hi");
    run.set_character_lengths([1u8, 1u8]);

    let mut slider = Node::new(Role::Slider);
    slider.set_bounds(Rect::new(0.0, 100.0, 200.0, 150.0));
    slider.set_numeric_value(10.0);
    slider.set_min_numeric_value(0.0);
    slider.set_max_numeric_value(100.0);
    slider.add_action(Action::SetValue);
    slider.add_action(Action::Increment);

    let initial = TreeUpdate {
        nodes: vec![
            (root_id, root),
            (input_id, input),
            (run_id, run),
            (slider_id, slider),
        ],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: input_id,
        kind: UpdateKind::Full,
    };

    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));

    // Hover enters input, moves to slider, then exits.
    let ev1 = adapter
        .on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 10.0)
        .expect("hover enter");
    assert_eq!(ev1.events().len(), 1);
    let input_vvid = match ev1.events()[0] {
        QueuedEvent::Simple { virtual_view_id, event_type } => {
            assert_eq!(event_type, EVENT_VIEW_HOVER_ENTER);
            virtual_view_id
        }
        _ => panic!("expected hover enter"),
    };
    assert_eq!(adapter.node_id_for_virtual_view(input_vvid), Some(input_id));

    let ev2 = adapter
        .on_hover_event(&mut act, MOTION_ACTION_HOVER_MOVE, 10.0, 120.0)
        .expect("hover move");
    assert_eq!(ev2.events().len(), 2);
    let slider_vvid = match ev2.events()[0] {
        QueuedEvent::Simple { virtual_view_id, event_type } => {
            assert_eq!(event_type, EVENT_VIEW_HOVER_ENTER);
            virtual_view_id
        }
        _ => panic!("expected hover enter"),
    };
    assert_eq!(adapter.node_id_for_virtual_view(slider_vvid), Some(slider_id));
    assert!(matches!(
        ev2.events()[1],
        QueuedEvent::Simple { virtual_view_id, event_type }
            if virtual_view_id == input_vvid && event_type == EVENT_VIEW_HOVER_EXIT
    ));

    let ev3 = adapter
        .on_hover_event(&mut act, MOTION_ACTION_HOVER_EXIT, 10.0, 120.0)
        .expect("hover exit");
    assert_eq!(ev3.events().len(), 1);

    // Traverse text run by character + slider increment + set_progress.
    let mut actions = RecordingActions::default();
    let _ev = adapter
        .perform_action(
            &mut actions,
            input_vvid,
            &PlatformAction::traverse_text(MOVEMENT_GRANULARITY_CHARACTER, true, false),
        )
        .expect("char traverse");
    let _ev = adapter
        .perform_action(
            &mut actions,
            slider_vvid,
            &PlatformAction::simple(ACTION_SCROLL_FORWARD),
        )
        .expect("slider increment");
    assert_eq!(actions.0.last().unwrap().action, Action::Increment);

    let _ev = adapter
        .perform_action(&mut actions, slider_vvid, &PlatformAction::set_progress(42.5))
        .expect("set progress");
    assert_eq!(actions.0.last().unwrap().action, Action::SetValue);
    assert_eq!(
        actions.0.last().unwrap().data,
        Some(ActionData::NumericValue(42.5))
    );
}
#[test]
fn adapter_long_text_unicode_beyond_64k() {
    let root_id = NodeId(1);
    let field_id = NodeId(2);
    // Build a >64 KiB Unicode document with multi-byte UTF-8 and 4-byte emoji surrogate pairs
    // crossing the 64 KiB checkpoint boundary.
    let chunk = "café 日本語 🚀 line\n";
    let mut content = String::with_capacity(72 * 1024);
    while content.len() < 66 * 1024 {
        content.push_str(chunk);
    }
    let tail_offset = content.len();
    content.push_str("alpha 🚀beta");
    let tail_utf16: usize = content[..tail_offset].encode_utf16().count();
    let rocket_byte = tail_offset + "alpha ".len();
    let rocket_end_byte = rocket_byte + "🚀".len();
    let rocket_utf16 = tail_utf16 + "alpha ".len();

    let mut root = Node::new(Role::Window);
    root.set_children(vec![field_id]);
    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value(content.as_str());
    field.set_text_selection(long_text_selection(field_id, rocket_byte, rocket_end_byte));
    field.add_action(Action::SetTextSelection);

    let initial = TreeUpdate {
        nodes: vec![(root_id, root), (field_id, field)],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: field_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(initial.clone(), true);
    let field_ref = tree.node_by_id(field_id).unwrap();
    let wrapper = NodeWrapper(&field_ref);
    assert!(wrapper.supports_text_navigation());
    // Rocket emoji spans 2 UTF-16 code units.
    assert_eq!(wrapper.text_selection(), Some((rocket_utf16, rocket_utf16 + 2)));

    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    let vvid = adapter.register_virtual_view_for_test(field_id);
    let mut actions = RecordingActions::default();

    // Set selection by UTF-16 index past 64 KiB -> round-trips to exact UTF-8 byte offsets.
    let beta_end_utf16 = rocket_utf16 + 2 + "beta".len();
    let _ev = adapter
        .perform_action(
            &mut actions,
            vvid,
            &PlatformAction::set_text_selection(rocket_utf16 as i32, beta_end_utf16 as i32),
        )
        .expect("set selection past 64 KiB");
    assert_eq!(
        actions.0.last().and_then(|r| r.data.as_ref()),
        Some(&ActionData::SetTextSelection(long_text_selection(
            field_id,
            rocket_byte,
            content.len(),
        )))
    );

    // Traverse backward by 1 character from end of "beta" ('a').
    let ev = adapter
        .perform_action(
            &mut actions,
            vvid,
            &PlatformAction::traverse_text(MOVEMENT_GRANULARITY_CHARACTER, false, false),
        )
        .expect("traverse backward past 64 KiB");
    assert!(ev.events().iter().any(|e| matches!(
        e,
        QueuedEvent::TextTraversed {
            virtual_view_id,
            granularity,
            forward: false,
            segment_start,
            segment_end,
        } if *virtual_view_id == vvid
            && *granularity == MOVEMENT_GRANULARITY_CHARACTER
            && *segment_start == (beta_end_utf16 - 1) as i32
            && *segment_end == beta_end_utf16 as i32
    )));
}

#[test]
fn bounds_in_parent_text_action_gate_and_active_descendant_focus() {
    let root_id = NodeId(1);
    let wrapper_id = NodeId(2);
    let list_id = NodeId(3);
    let item_id = NodeId(4);
    let readonly_label_id = NodeId(5);
    let run_id = NodeId(6);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 800.0));
    root.set_children(vec![wrapper_id]);

    let mut wrapper = Node::new(Role::GenericContainer);
    wrapper.set_children(vec![list_id, readonly_label_id]);

    let mut list = Node::new(Role::ListBox);
    list.set_bounds(Rect::new(20.0, 50.0, 320.0, 450.0));
    list.set_children(vec![item_id]);
    list.set_active_descendant(item_id);

    let mut item = Node::new(Role::ListBoxOption);
    item.set_bounds(Rect::new(30.0, 80.0, 310.0, 120.0));

    let mut readonly_label = Node::new(Role::Label);
    readonly_label.set_children(vec![run_id]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("static");
    run.set_character_lengths([1u8; 6]);

    let initial = TreeUpdate {
        nodes: vec![
            (root_id, root),
            (wrapper_id, wrapper),
            (list_id, list),
            (item_id, item),
            (readonly_label_id, readonly_label),
            (run_id, run),
        ],
        tree: Some(TreeInfo::new(root_id)),
        tree_id: TreeId::ROOT,
        focus: list_id,
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(initial.clone(), true);
    // bounds_in_parent is relative to exposed parent (list at 20,50 -> item at 30,80..310,120 => 10,30..290,70).
    let item_ref = tree.node_by_id(item_id).unwrap();
    assert_eq!(NodeWrapper(&item_ref).bounds_in_parent(), Some([10, 30, 290, 70]));
    // list's exposed parent is root (GenericContainer skipped), root at 0,0 -> 20,50..320,450.
    let list_ref = tree.node_by_id(list_id).unwrap();
    assert_eq!(NodeWrapper(&list_ref).bounds_in_parent(), Some([20, 50, 320, 450]));
    // Label with TextRuns but no SetTextSelection action must NOT advertise text navigation actions.
    let label_ref = tree.node_by_id(readonly_label_id).unwrap();
    assert!(label_ref.supports_text_ranges());
    assert!(!NodeWrapper(&label_ref).supports_text_navigation());

    // Adapter::focus_node_id resolves active_descendant from list_id -> item_id.
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    assert_eq!(adapter.focus_node_id(), Some(item_id));
    let item_vvid = adapter.register_virtual_view_for_test(item_id);
    assert_eq!(adapter.virtual_view_id_for_node(item_id), Some(item_vvid));
    assert_eq!(adapter.virtual_view_id_for_node(root_id), Some(HOST_VIEW_ID));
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

fn inc_update(focus: NodeId, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: None,
        tree_id: TreeId::ROOT,
        focus,
        kind: UpdateKind::Incremental,
    }
}

fn click_btn(rect: Rect) -> Node {
    let mut n = Node::new(Role::Button);
    n.set_bounds(rect);
    n.add_action(Action::Click);
    n
}

fn assert_pruned_focus_hover(
    ev: &[QueuedEvent],
    adapter: &mut Adapter,
    actions: &mut RecordingActions,
    id: NodeId,
    vvid: i32,
) {
    assert!(ev.contains(&QueuedEvent::InvalidateHost));
    assert!(ev.contains(&QueuedEvent::Simple {
        virtual_view_id: vvid,
        event_type: EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
    }));
    assert!(ev.contains(&QueuedEvent::Simple {
        virtual_view_id: vvid,
        event_type: EVENT_VIEW_HOVER_EXIT,
    }));
    assert_eq!(adapter.accessibility_focus_for_test(), None);
    assert_eq!(adapter.hover_target_for_test(), None);
    assert_eq!(adapter.node_id_for_virtual_view(vvid), None);
    assert_eq!(adapter.virtual_view_id_for_node(id), None);
    assert!(adapter.perform_action(actions, vvid, &PlatformAction::simple(ACTION_CLICK)).is_none());
    assert!(adapter.perform_action(actions, vvid, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).is_none());
    assert!(actions.0.is_empty());
}

#[test]
fn placeholder_adapter_ignores_incremental_update_until_initial_tree() {
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(None);
    adapter.activate_for_test(&mut act);
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), None);

    let incremental = inc_update(NodeId(0), vec![(NodeId(2), Node::new(Role::Button))]);
    assert!(adapter.update_if_active(|| incremental).is_none());
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), None);

    let root_id = NodeId(10);
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(11)]);
    let initial = full_update(root_id, root_id, vec![(root_id, root), (NodeId(11), Node::new(Role::Button))]);
    let ev = adapter.update_if_active(|| initial).expect("full initial tree promotes Placeholder -> Active");
    assert!(!ev.events().is_empty());
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), Some(root_id));
}

#[test]
fn hiding_node_and_subtree_prunes_clears_focus_hover_and_refuses_actions() {
    let (root_id, btn_id, group_id, nested_btn_id) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 400.0));
    root.set_children(vec![btn_id, group_id]);
    let mut group = Node::new(Role::Group);
    group.set_bounds(Rect::new(0.0, 100.0, 200.0, 200.0));
    group.set_children(vec![nested_btn_id]);

    let initial = full_update(
        root_id,
        root_id,
        vec![
            (root_id, root),
            (btn_id, click_btn(Rect::new(0.0, 0.0, 100.0, 50.0))),
            (group_id, group),
            (nested_btn_id, click_btn(Rect::new(0.0, 100.0, 100.0, 150.0))),
        ],
    );
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    let _hover = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 10.0).expect("hover btn");
    let btn_vvid = adapter.virtual_view_id_for_node(btn_id).expect("btn mapped");
    let mut actions = RecordingActions::default();
    let _focus = adapter.perform_action(&mut actions, btn_vvid, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("focus btn");

    let mut hidden_btn = click_btn(Rect::new(0.0, 0.0, 100.0, 50.0));
    hidden_btn.set_hidden();
    let hide_ev = adapter.update_if_active(|| inc_update(root_id, vec![(btn_id, hidden_btn)])).expect("hide events");
    assert_pruned_focus_hover(hide_ev.events(), &mut adapter, &mut actions, btn_id, btn_vvid);

    let _hover2 = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 120.0).expect("hover nested");
    let nested_vvid = adapter.virtual_view_id_for_node(nested_btn_id).expect("nested mapped");
    let _focus2 = adapter.perform_action(&mut actions, nested_vvid, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("focus nested");

    let mut hidden_group = Node::new(Role::Group);
    hidden_group.set_bounds(Rect::new(0.0, 100.0, 200.0, 200.0));
    hidden_group.set_children(vec![nested_btn_id]);
    hidden_group.set_hidden();
    let subtree_ev = adapter.update_if_active(|| inc_update(root_id, vec![(group_id, hidden_group)])).expect("subtree hide events");
    assert_pruned_focus_hover(subtree_ev.events(), &mut adapter, &mut actions, nested_btn_id, nested_vvid);
}

#[test]
fn scroll_clip_exclusion_prunes_focus_hover_and_refuses_actions() {
    let (root_id, scroll_id, item0, item1, item2, item3) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6));
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 200.0, 400.0));
    root.set_children(vec![scroll_id]);
    let mut scroll = Node::new(Role::Group);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    scroll.set_children(vec![item0, item1, item2, item3]);

    let initial = full_update(
        root_id,
        root_id,
        vec![
            (root_id, root),
            (scroll_id, scroll),
            (item0, click_btn(Rect::new(0.0, 0.0, 100.0, 50.0))),
            (item1, click_btn(Rect::new(0.0, 50.0, 100.0, 100.0))),
            (item2, click_btn(Rect::new(0.0, 100.0, 100.0, 150.0))),
            (item3, click_btn(Rect::new(0.0, 200.0, 100.0, 250.0))),
        ],
    );
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    let _hover = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 10.0).expect("hover item0");
    let vvid0 = adapter.virtual_view_id_for_node(item0).expect("item0 mapped");
    let vvid1 = adapter.register_virtual_view_for_test(item1);
    let mut actions = RecordingActions::default();
    let _focus = adapter.perform_action(&mut actions, vvid0, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("focus item0");

    let mut moved_scroll = Node::new(Role::Group);
    moved_scroll.set_clips_children();
    moved_scroll.set_bounds(Rect::new(0.0, 200.0, 100.0, 300.0));
    moved_scroll.set_children(vec![item0, item1, item2, item3]);
    let clip_ev = adapter.update_if_active(|| inc_update(root_id, vec![(scroll_id, moved_scroll)])).expect("scroll clip events");
    assert_pruned_focus_hover(clip_ev.events(), &mut adapter, &mut actions, item0, vvid0);
    assert_eq!(adapter.node_id_for_virtual_view(vvid1), None);
    assert_eq!(adapter.virtual_view_id_for_node(item1), None);
    assert!(adapter.perform_action(&mut actions, vvid1, &PlatformAction::simple(ACTION_CLICK)).is_none());
    assert!(adapter.perform_action(&mut actions, vvid1, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).is_none());
    assert!(actions.0.is_empty());
}

#[test]
fn input_focused_node_hidden_or_clipped_is_pruned_and_refused() {
    let (root_id, scroll_id, item0, item1, item2, ok_btn) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5), NodeId(6));
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 300.0, 400.0));
    root.set_children(vec![scroll_id, ok_btn]);
    let mut scroll = Node::new(Role::Group);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    scroll.set_children(vec![item0, item1, item2]);

    // Input focus coincides with accessibility focus and hover on item0.
    let initial = full_update(
        root_id,
        item0,
        vec![
            (root_id, root),
            (scroll_id, scroll),
            (item0, click_btn(Rect::new(0.0, 0.0, 100.0, 50.0))),
            (item1, click_btn(Rect::new(0.0, 50.0, 100.0, 100.0))),
            (item2, click_btn(Rect::new(0.0, 200.0, 100.0, 250.0))),
            (ok_btn, click_btn(Rect::new(150.0, 0.0, 250.0, 50.0))),
        ],
    );
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    let _hover = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 10.0).expect("hover item0");
    let vvid0 = adapter.virtual_view_id_for_node(item0).expect("item0 mapped");
    let mut actions = RecordingActions::default();
    let _focus = adapter.perform_action(&mut actions, vvid0, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("a11y focus item0");

    // 1. Scroll-clip item0 while it STILL holds input focus (focus stays item0).
    let mut moved_scroll = Node::new(Role::Group);
    moved_scroll.set_clips_children();
    moved_scroll.set_bounds(Rect::new(0.0, 200.0, 100.0, 300.0));
    moved_scroll.set_children(vec![item0, item1, item2]);
    let clip_ev = adapter.update_if_active(|| inc_update(item0, vec![(scroll_id, moved_scroll)])).expect("clipped focused node pruned");
    assert_pruned_focus_hover(clip_ev.events(), &mut adapter, &mut actions, item0, vvid0);

    // 2. Visible input-focused ok_btn remains exposed and actionable until hidden in-place.
    let _ev_focus = adapter.update_if_active(|| inc_update(ok_btn, Vec::new()));
    let _hover_ok = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 180.0, 10.0).expect("hover ok_btn");
    let ok_vvid = adapter.virtual_view_id_for_node(ok_btn).expect("ok_btn exposed while focused");
    let _focus_ok = adapter.perform_action(&mut actions, ok_vvid, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("a11y focus ok_btn");
    let _click_ok = adapter.perform_action(&mut actions, ok_vvid, &PlatformAction::simple(ACTION_CLICK)).expect("click ok_btn");
    assert_eq!(actions.0.len(), 1);
    actions.0.clear();

    // Hide ok_btn in-place while it STILL holds input focus.
    let mut hidden_ok = click_btn(Rect::new(150.0, 0.0, 250.0, 50.0));
    hidden_ok.set_hidden();
    let hide_ev = adapter.update_if_active(|| inc_update(ok_btn, vec![(ok_btn, hidden_ok)])).expect("hidden focused node pruned");
    assert_pruned_focus_hover(hide_ev.events(), &mut adapter, &mut actions, ok_btn, ok_vvid);
}

#[test]
fn generic_container_between_clipped_or_hidden_ancestor_and_focused_descendant() {
    let (root_id, scroll_id, row0, wrap0, btn0, row1, row2, panel_id, wrap_p, btn_p) = (
        NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5),
        NodeId(6), NodeId(7), NodeId(8), NodeId(9), NodeId(10),
    );
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 300.0, 400.0));
    root.set_children(vec![scroll_id, panel_id]);

    let mut scroll = Node::new(Role::Group);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 100.0, 100.0));
    scroll.set_children(vec![row0, row1, row2]);

    let mut r0 = Node::new(Role::Group);
    r0.set_bounds(Rect::new(0.0, 0.0, 100.0, 50.0));
    r0.set_children(vec![wrap0]);
    let mut w0 = Node::new(Role::GenericContainer);
    w0.set_children(vec![btn0]);

    let mut panel = Node::new(Role::Group);
    panel.set_bounds(Rect::new(150.0, 0.0, 250.0, 100.0));
    panel.set_children(vec![wrap_p]);
    let mut wp = Node::new(Role::GenericContainer);
    wp.set_children(vec![btn_p]);

    let initial = full_update(
        root_id,
        btn0,
        vec![
            (root_id, root),
            (scroll_id, scroll),
            (row0, r0),
            (wrap0, w0),
            (btn0, click_btn(Rect::new(0.0, 0.0, 100.0, 50.0))),
            (row1, click_btn(Rect::new(0.0, 50.0, 100.0, 100.0))),
            (row2, click_btn(Rect::new(0.0, 200.0, 100.0, 250.0))),
            (panel_id, panel),
            (wrap_p, wp),
            (btn_p, click_btn(Rect::new(150.0, 0.0, 250.0, 50.0))),
        ],
    );
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    let _hover0 = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 10.0, 10.0).expect("hover btn0");
    let vvid0 = adapter.virtual_view_id_for_node(btn0).expect("btn0 mapped");
    let mut actions = RecordingActions::default();
    let _focus0 = adapter.perform_action(&mut actions, vvid0, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("a11y focus btn0");

    // 1. Scroll-clip row0 (ancestor above GenericContainer wrap0) while btn0 holds input + a11y focus + hover.
    let mut moved_scroll = Node::new(Role::Group);
    moved_scroll.set_clips_children();
    moved_scroll.set_bounds(Rect::new(0.0, 200.0, 100.0, 300.0));
    moved_scroll.set_children(vec![row0, row1, row2]);
    let clip_ev = adapter.update_if_active(|| inc_update(btn0, vec![(scroll_id, moved_scroll)])).expect("nested clipped descendant pruned");
    assert_pruned_focus_hover(clip_ev.events(), &mut adapter, &mut actions, btn0, vvid0);

    // 2. Hide panel (ancestor above GenericContainer wrap_p) while btn_p holds input + a11y focus + hover.
    let _ev_f = adapter.update_if_active(|| inc_update(btn_p, Vec::new()));
    let _hover_p = adapter.on_hover_event(&mut act, MOTION_ACTION_HOVER_ENTER, 180.0, 10.0).expect("hover btn_p");
    let vvid_p = adapter.virtual_view_id_for_node(btn_p).expect("btn_p mapped");
    let _focus_p = adapter.perform_action(&mut actions, vvid_p, &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS)).expect("a11y focus btn_p");

    let mut hidden_panel = Node::new(Role::Group);
    hidden_panel.set_bounds(Rect::new(150.0, 0.0, 250.0, 100.0));
    hidden_panel.set_children(vec![wrap_p]);
    hidden_panel.set_hidden();
    let hide_ev = adapter.update_if_active(|| inc_update(btn_p, vec![(panel_id, hidden_panel)])).expect("nested hidden descendant pruned");
    assert_pruned_focus_hover(hide_ev.events(), &mut adapter, &mut actions, btn_p, vvid_p);
}

#[test]
fn text_run_and_generic_container_updates_propagate_deduped_text_changed() {
    let (root_id, input_id, wrap_id, run1_id, run2_id) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    let mut root = Node::new(Role::Window);
    root.set_children(vec![input_id]);
    let mut input = Node::new(Role::MultilineTextInput);
    input.set_children(vec![wrap_id]);
    let mut wrap = Node::new(Role::GenericContainer);
    wrap.set_children(vec![run1_id, run2_id]);
    let make_run = |s: &str| {
        let mut r = Node::new(Role::TextRun);
        r.set_value(s);
        r.set_character_lengths(vec![1u8; s.len()]);
        r
    };

    let initial = full_update(
        root_id,
        input_id,
        vec![
            (root_id, root),
            (input_id, input),
            (wrap_id, wrap),
            (run1_id, make_run("hello ")),
            (run2_id, make_run("world")),
        ],
    );
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    let input_vvid = adapter.register_virtual_view_for_test(input_id);

    let text_changes = |ev: &[QueuedEvent]| -> Vec<QueuedEvent> {
        ev.iter().filter(|e| matches!(e, QueuedEvent::TextChanged { .. })).cloned().collect()
    };

    // 1. Updating only a TextRun child propagates TextChanged to the exposed parent.
    let ev1 = adapter.update_if_active(|| inc_update(input_id, vec![(run1_id, make_run("hi "))])).expect("TextRun update");
    assert_eq!(
        text_changes(ev1.events()),
        vec![QueuedEvent::TextChanged { virtual_view_id: input_vvid, old: "hello world".into(), new: "hi world".into() }]
    );

    // 2. Updating both TextRuns, GenericContainer, and parent in one update emits exactly ONE TextChanged.
    let mut wrap_same = Node::new(Role::GenericContainer);
    wrap_same.set_children(vec![run1_id, run2_id]);
    let mut input_same = Node::new(Role::MultilineTextInput);
    input_same.set_children(vec![wrap_id]);
    let ev2 = adapter
        .update_if_active(|| {
            inc_update(
                input_id,
                vec![
                    (run1_id, make_run("hey ")),
                    (run2_id, make_run("there")),
                    (wrap_id, wrap_same),
                    (input_id, input_same),
                ],
            )
        })
        .expect("batched update");
    assert_eq!(
        text_changes(ev2.events()),
        vec![QueuedEvent::TextChanged { virtual_view_id: input_vvid, old: "hi world".into(), new: "hey there".into() }]
    );

    // 3. Updating only GenericContainer children (dropping run2) propagates TextChanged to parent.
    let mut wrap_drop = Node::new(Role::GenericContainer);
    wrap_drop.set_children(vec![run1_id]);
    let ev3 = adapter.update_if_active(|| inc_update(input_id, vec![(wrap_id, wrap_drop)])).expect("GenericContainer update");
    assert_eq!(
        text_changes(ev3.events()),
        vec![QueuedEvent::TextChanged { virtual_view_id: input_vvid, old: "hey there".into(), new: "hey ".into() }]
    );
}

#[test]
fn adapter_commit_shared_adopts_tree_and_emits_deltas() {
    use crate::{DetachMode, SharedA11yTree};

    struct PendingActivation;
    impl ActivationHandler for PendingActivation {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            None
        }
    }

    let mut adapter = Adapter::default();
    let mut act = PendingActivation;
    adapter.activate_for_test(&mut act);
    assert!(adapter.active_tree().is_none());

    let mut root = Node::new(Role::Window);
    root.set_children([NodeId(1)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Run");

    let mut shared = SharedA11yTree::empty();
    let events = adapter.commit_shared_full(
        &mut shared,
        &mut |tree| {
            tree.reset_full_with_prints(
                TreeInfo::new(NodeId(0)),
                TreeId::ROOT,
                NodeId(1),
                1,
                vec![(NodeId(0), root.clone(), 1), (NodeId(1), btn.clone(), 2)],
            );
        },
        &mut |_tree, _handler| unreachable!("Placeholder must use apply_reset"),
    );
    assert!(events.is_some());
    assert!(adapter.active_tree().is_some_and(|t| t.ptr_eq(&shared)));
    assert_eq!(adapter.focus_node_id(), Some(NodeId(1)));

    let mut btn2 = Node::new(Role::Button);
    btn2.set_label("Stop");
    let delta_events = adapter.commit_shared_delta(&mut shared, &mut |tree, handler| {
        tree.transact(
            UpdateKind::Incremental,
            DetachMode::Explicit,
            NodeId(1),
            |tx| {
                let _ = tx.upsert(NodeId(1), btn2.clone(), 3, 2, false);
            },
            handler,
        );
    });
    assert!(delta_events.is_some());
    assert_eq!(
        shared.read().entry(NodeId(1)).unwrap().node.label(),
        Some("Stop")
    );
}

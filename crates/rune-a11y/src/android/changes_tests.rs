//! Host-runnable regression and parity tests for incremental Android change handling,
//! single-pass `android_filter` helpers, and zero-allocation UTF-16 `text_change_diff`.

#![forbid(unsafe_code)]

use crate::filter::{FilterResult, is_clipped_by_scroll_parent};
use crate::geometry::Rect;
use crate::long_text::long_text_selection;
use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::{ActivationHandler, Live, Role};
use crate::tree::{A11yTree, NodeRef};

use super::action::PlatformAction;
use super::adapter::Adapter;
use super::event::{QueuedEvent, text_change_diff};
use super::node::NodeWrapper;
use super::util::{
    ACTION_ACCESSIBILITY_FOCUS, EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED, HOST_VIEW_ID, NodeIdMap,
    android_filter, android_filter_local, android_filter_under_exposed_parent,
    android_filter_with_hidden, android_filtered_parent,
};

struct StaticActivation(Option<TreeUpdate>);
impl ActivationHandler for StaticActivation {
    fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
        self.0.take()
    }
}

#[derive(Default)]
struct NoopActions;
impl crate::roles::ActionHandler for NoopActions {
    fn do_action(&mut self, _request: crate::roles::ActionRequest) {}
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

fn make_run(text: &str) -> Node {
    let mut run = Node::new(Role::TextRun);
    run.set_value(text);
    run.set_character_lengths(vec![1u8; text.len()]);
    run
}

fn active_adapter(initial: TreeUpdate) -> Adapter {
    let mut adapter = Adapter::default();
    let mut act = StaticActivation(Some(initial));
    adapter.activate_for_test(&mut act);
    adapter
}

fn text_changed_events(events: &[QueuedEvent]) -> Vec<(i32, &str, &str)> {
    events
        .iter()
        .filter_map(|e| match e {
            QueuedEvent::TextChanged {
                virtual_view_id,
                old,
                new,
            } => Some((*virtual_view_id, old.as_str(), new.as_str())),
            _ => None,
        })
        .collect()
}

fn live_region_ids(events: &[QueuedEvent]) -> Vec<i32> {
    events
        .iter()
        .filter_map(|e| match e {
            QueuedEvent::WindowContentChanged { virtual_view_id }
                if *virtual_view_id != HOST_VIEW_ID =>
            {
                Some(*virtual_view_id)
            }
            _ => None,
        })
        .collect()
}

#[test]
fn unchanged_update_emits_no_events() {
    let (root_id, btn_id) = (NodeId(1), NodeId(2));
    let mut root = Node::new(Role::Window);
    root.set_children(vec![btn_id]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Save");
    btn.set_bounds(Rect::new(0.0, 0.0, 80.0, 40.0));

    let mut adapter = active_adapter(full_update(
        root_id,
        root_id,
        vec![(root_id, root.clone()), (btn_id, btn.clone())],
    ));
    assert!(
        adapter
            .update_if_active(|| inc_update(root_id, vec![(btn_id, btn.clone())]))
            .is_none()
    );
    assert!(
        adapter
            .update_if_active(|| full_update(root_id, root_id, vec![(root_id, root), (btn_id, btn)]))
            .is_none()
    );
    assert_eq!(adapter.mapped_node_count(), 0);
}

#[test]
fn non_text_updates_skip_spurious_text_and_live_events() {
    let (root_id, doc_id, run_id, field_id, label_id, btn_id, slider_id) = (
        NodeId(1),
        NodeId(2),
        NodeId(3),
        NodeId(4),
        NodeId(5),
        NodeId(6),
        NodeId(7),
    );
    let mut root = Node::new(Role::Window);
    root.set_children(vec![doc_id, field_id, label_id, btn_id, slider_id]);

    let mut doc = Node::new(Role::Document);
    doc.set_bounds(Rect::new(0.0, 0.0, 300.0, 300.0));
    doc.set_children(vec![run_id]);
    let run = make_run("hello world");

    let mut field = Node::new(Role::MultilineTextInput);
    field.set_value("long buffer content");
    field.set_bounds(Rect::new(0.0, 310.0, 300.0, 360.0));
    field.set_text_selection(long_text_selection(field_id, 0, 0));

    let mut label = Node::new(Role::Label);
    label.set_value("status");

    let mut btn = Node::new(Role::Button);
    btn.set_label("OK");
    btn.set_bounds(Rect::new(0.0, 370.0, 100.0, 410.0));

    let mut slider = Node::new(Role::Slider);
    slider.set_numeric_value(10.0);
    slider.set_min_numeric_value(0.0);
    slider.set_max_numeric_value(100.0);
    slider.set_bounds(Rect::new(0.0, 420.0, 200.0, 460.0));

    let mut adapter = active_adapter(full_update(
        root_id,
        root_id,
        vec![
            (root_id, root),
            (doc_id, doc.clone()),
            (run_id, run.clone()),
            (field_id, field.clone()),
            (label_id, label.clone()),
            (btn_id, btn.clone()),
            (slider_id, slider.clone()),
        ],
    ));

    // Bounds-only updates emit no TextChanged, TextSelectionChanged, RangeValueChanged, or live
    // events, and allocate no virtual view IDs.
    let mut doc_moved = doc;
    doc_moved.set_bounds(Rect::new(0.0, 10.0, 300.0, 310.0));
    let mut run_moved = run;
    run_moved.set_bounds(Rect::new(0.0, 10.0, 100.0, 30.0));
    let mut btn_moved = btn;
    btn_moved.set_bounds(Rect::new(0.0, 380.0, 100.0, 420.0));
    let mut slider_moved = slider.clone();
    slider_moved.set_bounds(Rect::new(0.0, 430.0, 200.0, 470.0));
    let mut label_updated = label;
    label_updated.set_value("updated");
    let ev = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![
                    (doc_id, doc_moved),
                    (run_id, run_moved),
                    (btn_id, btn_moved),
                    (slider_id, slider_moved),
                    (label_id, label_updated),
                ],
            )
        })
        .expect("window content changed");
    assert!(text_changed_events(ev.events()).is_empty());
    assert!(live_region_ids(ev.events()).is_empty());
    assert!(
        !ev.events()
            .iter()
            .any(|e| matches!(e, QueuedEvent::RangeValueChanged { .. }))
    );
    assert_eq!(adapter.mapped_node_count(), 0);

    // Description-only update on long-text field emits no TextChanged.
    let mut field_desc = field.clone();
    field_desc.set_description("helper");
    let ev_desc = adapter
        .update_if_active(|| inc_update(root_id, vec![(field_id, field_desc.clone())]))
        .expect("desc update");
    assert!(text_changed_events(ev_desc.events()).is_empty());

    // Combined bounds-only update + focus gain on a node with selection still emits
    // TextSelectionChanged even though the node's own ChangeFlags omit SELECTION_OR_STATE.
    let field_vvid = adapter.register_virtual_view_for_test(field_id);
    let mut field_moved = field_desc.clone();
    field_moved.set_bounds(Rect::new(0.0, 320.0, 300.0, 370.0));
    let ev_focus = adapter
        .update_if_active(|| inc_update(field_id, vec![(field_id, field_moved.clone())]))
        .expect("focus+bounds update");
    assert!(text_changed_events(ev_focus.events()).is_empty());
    assert!(ev_focus.events().iter().any(|e| matches!(
        e,
        QueuedEvent::TextSelectionChanged {
            virtual_view_id,
            start: 0,
            end: 0,
            ..
        } if *virtual_view_id == field_vvid
    )));

    // Selection-only update emits TextSelectionChanged without TextChanged.
    let mut field_sel = field_moved;
    field_sel.set_text_selection(long_text_selection(field_id, 0, 4));
    let ev_sel = adapter
        .update_if_active(|| inc_update(field_id, vec![(field_id, field_sel.clone())]))
        .expect("sel update");
    assert!(text_changed_events(ev_sel.events()).is_empty());
    assert!(ev_sel.events().iter().any(|e| matches!(
        e,
        QueuedEvent::TextSelectionChanged {
            virtual_view_id,
            start: 0,
            end: 4,
            ..
        } if *virtual_view_id == field_vvid
    )));

    // ScrolledOnly fast path sets only BOUNDS_OR_TRANSFORM | NUMERIC_OR_SCROLL even when
    // text_selection changes with unchanged focus; TextSelectionChanged must still fire.
    let mut field_scroll_sel = field_sel.clone();
    field_scroll_sel.set_text_selection(long_text_selection(field_id, 1, 3));
    let ev_scroll_sel = adapter
        .update_if_active(|| TreeUpdate {
            nodes: vec![(field_id, field_scroll_sel)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: field_id,
            kind: UpdateKind::ScrolledOnly,
        })
        .expect("scrolled-only sel update");
    assert!(text_changed_events(ev_scroll_sel.events()).is_empty());
    assert!(ev_scroll_sel.events().iter().any(|e| matches!(
        e,
        QueuedEvent::TextSelectionChanged {
            virtual_view_id,
            start: 1,
            end: 3,
            ..
        } if *virtual_view_id == field_vvid
    )));

    // Value edit emits exact TextChanged.
    let mut field_edit = field_sel;
    field_edit.set_value("edited");
    let ev_edit = adapter
        .update_if_active(|| inc_update(field_id, vec![(field_id, field_edit)]))
        .expect("edit update");
    assert_eq!(
        text_changed_events(ev_edit.events()),
        vec![(field_vvid, "long buffer content", "edited")]
    );

    // Numeric update emits RangeValueChanged.
    let mut slider_val = slider;
    slider_val.set_bounds(Rect::new(0.0, 430.0, 200.0, 470.0));
    slider_val.set_numeric_value(25.0);
    let ev_slider = adapter
        .update_if_active(|| inc_update(field_id, vec![(slider_id, slider_val)]))
        .expect("slider update");
    assert!(
        ev_slider
            .events()
            .iter()
            .any(|e| matches!(e, QueuedEvent::RangeValueChanged { range, .. } if range.current == 25.0))
    );
}

#[test]
fn deferred_document_text_changes_flush_regardless_of_order() {
    let (root_id, doc1_id, para_id, t1_id, t2_id, input_id, in_run_id, doc2_id) = (
        NodeId(1),
        NodeId(2),
        NodeId(3),
        NodeId(4),
        NodeId(5),
        NodeId(6),
        NodeId(7),
        NodeId(8),
    );
    let mut root = Node::new(Role::Window);
    root.set_children(vec![doc1_id, doc2_id]);
    let mut doc1 = Node::new(Role::Document);
    doc1.set_children(vec![para_id, input_id]);
    let mut para = Node::new(Role::Paragraph);
    para.set_children(vec![t1_id, t2_id]);
    let mut input = Node::new(Role::TextInput);
    input.set_children(vec![in_run_id]);
    let doc2 = Node::new(Role::Document);

    let mut adapter = active_adapter(full_update(
        root_id,
        root_id,
        vec![
            (root_id, root),
            (doc1_id, doc1.clone()),
            (para_id, para.clone()),
            (t1_id, make_run("A")),
            (t2_id, make_run("B")),
            (input_id, input.clone()),
            (in_run_id, make_run("X")),
            (doc2_id, doc2.clone()),
        ],
    ));
    let doc1_vvid = adapter.register_virtual_view_for_test(doc1_id);
    let input_vvid = adapter.register_virtual_view_for_test(input_id);
    let doc2_vvid = adapter.register_virtual_view_for_test(doc2_id);

    // 1. Editing a TextRun inside nested TextInput updates input only (TextInput is a text
    // barrier), even when doc1 also gets a bounds-only update.
    let mut doc1_b1 = doc1;
    doc1_b1.set_bounds(Rect::new(0.0, 1.0, 100.0, 100.0));
    let ev1 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![(doc1_id, doc1_b1.clone()), (in_run_id, make_run("Y"))],
            )
        })
        .expect("input edit");
    assert_eq!(text_changed_events(ev1.events()), vec![(input_vvid, "X", "Y")]);

    // 2. doc1 bounds-only listed BEFORE para child reorder [t1, t2] -> [t2, t1]: doc1 is queued in
    // skipped_text_containers and flushed when para updates.
    let mut doc1_b2 = doc1_b1;
    doc1_b2.set_bounds(Rect::new(0.0, 2.0, 100.0, 100.0));
    let mut para_rev = para;
    para_rev.set_children(vec![t2_id, t1_id]);
    let ev2 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![(doc1_id, doc1_b2.clone()), (para_id, para_rev.clone())],
            )
        })
        .expect("reorder");
    assert!(
        text_changed_events(ev2.events()).contains(&(doc1_vvid, "AB", "BA"))
    );

    // 3. doc1 bounds-only listed BEFORE para flips Role::Paragraph -> Role::TextInput (barrier).
    let mut doc1_b3 = doc1_b2;
    doc1_b3.set_bounds(Rect::new(0.0, 3.0, 100.0, 100.0));
    let mut para_as_input = para_rev;
    para_as_input.set_role(Role::TextInput);
    let ev3 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![(doc1_id, doc1_b3.clone()), (para_id, para_as_input.clone())],
            )
        })
        .expect("barrier flip");
    assert!(
        text_changed_events(ev3.events()).contains(&(doc1_vvid, "BA", ""))
    );

    // Flip back to Paragraph and check TextRun -> Label role change listed after doc1 bounds.
    let mut para_back = para_as_input;
    para_back.set_role(Role::Paragraph);
    drop(adapter.update_if_active(|| inc_update(root_id, vec![(para_id, para_back.clone())])));

    let mut doc1_b4 = doc1_b3;
    doc1_b4.set_bounds(Rect::new(0.0, 4.0, 100.0, 100.0));
    let mut t1_label = Node::new(Role::Label);
    t1_label.set_value("A");
    let ev4 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![(doc1_id, doc1_b4), (t1_id, t1_label)],
            )
        })
        .expect("textrun to label");
    assert!(
        text_changed_events(ev4.events()).contains(&(doc1_vvid, "BA", "B"))
    );

    // 4. Reparent t2 from para (doc1) into doc2 updates both documents.
    let mut para_empty = para_back;
    para_empty.set_children(vec![t1_id]);
    let mut doc2_with_t2 = doc2;
    doc2_with_t2.set_children(vec![t2_id]);
    let mut doc1_b5 = Node::new(Role::Document);
    doc1_b5.set_bounds(Rect::new(0.0, 5.0, 100.0, 100.0));
    doc1_b5.set_children(vec![para_id, input_id]);
    let ev5 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![
                    (doc1_id, doc1_b5),
                    (para_id, para_empty),
                    (doc2_id, doc2_with_t2),
                ],
            )
        })
        .expect("reparent");
    let changes = text_changed_events(ev5.events());
    assert!(changes.contains(&(doc1_vvid, "B", "")));
    assert!(changes.contains(&(doc2_vvid, "", "B")));
}

#[test]
fn wrapper_bounds_and_run_role_change_emit_on_untouched_document() {
    for wrapper_first in [true, false] {
        let (root_id, doc_id, wrap_id, run_id) = (NodeId(1), NodeId(2), NodeId(3), NodeId(4));
        let mut root = Node::new(Role::Window);
        root.set_children(vec![doc_id]);
        let mut doc = Node::new(Role::Document);
        doc.set_children(vec![wrap_id]);
        let mut wrap = Node::new(Role::GenericContainer);
        wrap.set_bounds(Rect::new(0.0, 0.0, 100.0, 20.0));
        wrap.set_children(vec![run_id]);
        let mut adapter = active_adapter(full_update(
            root_id,
            root_id,
            vec![
                (root_id, root),
                (doc_id, doc),
                (wrap_id, wrap.clone()),
                (run_id, make_run("A")),
            ],
        ));
        let doc_vvid = adapter.register_virtual_view_for_test(doc_id);
        let mut wrap_moved = wrap;
        wrap_moved.set_bounds(Rect::new(0.0, 10.0, 100.0, 30.0));
        let mut run_as_label = Node::new(Role::Label);
        run_as_label.set_value("A");
        let updates = if wrapper_first {
            vec![(wrap_id, wrap_moved), (run_id, run_as_label)]
        } else {
            vec![(run_id, run_as_label), (wrap_id, wrap_moved)]
        };
        let ev = adapter
            .update_if_active(|| inc_update(root_id, updates))
            .expect("wrapper+role update");
        let doc_events: Vec<_> = text_changed_events(ev.events())
            .into_iter()
            .filter(|&(id, _, _)| id == doc_vvid)
            .collect();
        assert_eq!(doc_events, vec![(doc_vvid, "A", "")], "wrapper_first={wrapper_first}");
    }
}

#[test]
fn hiding_root_prunes_ordinary_mapped_descendants() {
    let root_id = NodeId(1);
    let child_ids: Vec<NodeId> = (10..20u64).map(NodeId).collect();
    let mut root = Node::new(Role::Window);
    root.set_children(child_ids.clone());
    let mut nodes = vec![(root_id, root.clone())];
    for &id in &child_ids {
        nodes.push((id, Node::new(Role::Button)));
    }
    let mut adapter = active_adapter(full_update(root_id, root_id, nodes));
    let v_first = adapter.register_virtual_view_for_test(child_ids[0]);
    let v_last = adapter.register_virtual_view_for_test(child_ids[9]);
    assert_eq!(adapter.mapped_node_count(), 2);

    root.set_hidden();
    drop(adapter.update_if_active(|| inc_update(root_id, vec![(root_id, root)])));
    assert_eq!(adapter.mapped_node_count(), 0);
    assert_eq!(adapter.node_id_for_virtual_view(v_first), None);
    assert_eq!(adapter.node_id_for_virtual_view(v_last), None);
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), Some(root_id));

    let mut moved_child = Node::new(Role::Button);
    moved_child.set_bounds(Rect::new(1.0, 1.0, 10.0, 10.0));
    drop(adapter.update_if_active(|| inc_update(root_id, vec![(child_ids[0], moved_child)])));
    assert_eq!(adapter.mapped_node_count(), 0);
}

#[test]
fn live_region_and_password_parity() {
    let (root_id, live_id, btn_live_id, child_lbl_id, pw_id, morph_id, added_live_id) = (
        NodeId(1),
        NodeId(2),
        NodeId(3),
        NodeId(4),
        NodeId(5),
        NodeId(6),
        NodeId(7),
    );
    let mut root = Node::new(Role::Window);
    root.set_children(vec![live_id, btn_live_id, pw_id, morph_id]);

    let mut live = Node::new(Role::Button);
    live.set_live(Live::Polite);
    live.set_label("alpha");
    live.set_value("beta");

    let mut btn_live = Node::new(Role::Button);
    btn_live.set_live(Live::Polite);
    btn_live.set_children(vec![child_lbl_id]);
    let mut child_lbl = Node::new(Role::Label);
    child_lbl.set_live(Live::Off);
    child_lbl.set_value("one");

    let mut pw = Node::new(Role::PasswordInput);
    pw.set_value("abc");

    let morph = Node::new(Role::Group);

    let mut adapter = active_adapter(full_update(
        root_id,
        root_id,
        vec![
            (root_id, root),
            (live_id, live.clone()),
            (btn_live_id, btn_live.clone()),
            (child_lbl_id, child_lbl),
            (pw_id, pw),
            (morph_id, morph),
        ],
    ));
    let live_vvid = adapter.register_virtual_view_for_test(live_id);
    let btn_live_vvid = adapter.register_virtual_view_for_test(btn_live_id);
    let pw_vvid = adapter.register_virtual_view_for_test(pw_id);
    let morph_vvid = adapter.register_virtual_view_for_test(morph_id);

    // Bounds-only change on live node with unchanged direct label emits no live event.
    let mut live_moved = live;
    live_moved.set_bounds(Rect::new(0.0, 1.0, 10.0, 10.0));
    let ev0 = adapter
        .update_if_active(|| inc_update(root_id, vec![(live_id, live_moved.clone())]))
        .expect("live moved");
    assert!(live_region_ids(ev0.events()).is_empty());

    // Role flip Button -> Label with unchanged label="alpha", value="beta" flips
    // content_description source without setting TEXT_OR_VALUE, and must still emit live event.
    let mut live_as_label = live_moved;
    live_as_label.set_role(Role::Label);
    let ev1 = adapter
        .update_if_active(|| inc_update(root_id, vec![(live_id, live_as_label)]))
        .expect("role flip");
    assert_eq!(live_region_ids(ev1.events()), vec![live_vvid]);

    // Button without direct label picks up updated child Label.
    let mut child_lbl2 = Node::new(Role::Label);
    child_lbl2.set_live(Live::Off);
    child_lbl2.set_value("two");
    let mut btn_live_moved = btn_live;
    btn_live_moved.set_bounds(Rect::new(0.0, 2.0, 10.0, 10.0));
    let ev2 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![(child_lbl_id, child_lbl2), (btn_live_id, btn_live_moved)],
            )
        })
        .expect("descendant live");
    assert_eq!(live_region_ids(ev2.events()), vec![btn_live_vvid]);

    // Password masking + Group -> Document empty-text transition + adding exposed live node.
    let mut pw2 = Node::new(Role::PasswordInput);
    pw2.set_value("abcd");
    let morph_doc = Node::new(Role::Document);
    let mut added_live = Node::new(Role::Label);
    added_live.set_live(Live::Assertive);
    added_live.set_value("Saved");
    let mut root2 = Node::new(Role::Window);
    root2.set_children(vec![live_id, btn_live_id, pw_id, morph_id, added_live_id]);
    let ev3 = adapter
        .update_if_active(|| {
            inc_update(
                root_id,
                vec![
                    (root_id, root2),
                    (pw_id, pw2),
                    (morph_id, morph_doc),
                    (added_live_id, added_live),
                ],
            )
        })
        .expect("pw+morph+add");
    let added_vvid = adapter
        .virtual_view_id_for_node(added_live_id)
        .expect("added live mapped");
    assert_eq!(live_region_ids(ev3.events()), vec![added_vvid]);
    let tc = text_changed_events(ev3.events());
    assert!(tc.contains(&(pw_vvid, "\u{2022}\u{2022}\u{2022}", "\u{2022}\u{2022}\u{2022}\u{2022}")));
    assert!(tc.contains(&(morph_vvid, "", "")));
}

#[test]
fn subtree_pruning_budget_sweep_reparent_and_root_change() {
    let (root_id, panel_id, keep_id, move_id, already_hidden_id) =
        (NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5));
    let mut panel_children = Vec::new();
    let mut nodes = Vec::new();
    for i in 0..24u64 {
        let id = NodeId(100 + i);
        panel_children.push(id);
        let mut child = Node::new(Role::Button);
        child.set_label("item");
        nodes.push((id, child));
    }
    let mut root = Node::new(Role::Window);
    root.set_children(vec![panel_id, keep_id, move_id, already_hidden_id]);
    let mut panel = Node::new(Role::Group);
    panel.set_children(panel_children.clone());
    let mut already_hidden = Node::new(Role::Group);
    already_hidden.set_hidden();
    nodes.push((root_id, root));
    nodes.push((panel_id, panel));
    nodes.push((keep_id, Node::new(Role::Button)));
    nodes.push((move_id, Node::new(Role::Button)));
    nodes.push((already_hidden_id, already_hidden));

    let mut adapter = active_adapter(full_update(root_id, root_id, nodes));
    let keep_vvid = adapter.register_virtual_view_for_test(keep_id);
    let move_vvid = adapter.register_virtual_view_for_test(move_id);
    let extra_hidden_vvid = adapter.register_virtual_view_for_test(NodeId(122));
    let target_id = NodeId(123);
    let target_vvid = adapter.register_virtual_view_for_test(target_id);
    let mut actions = NoopActions;
    drop(adapter.perform_action(
        &mut actions,
        target_vvid,
        &PlatformAction::simple(ACTION_ACCESSIBILITY_FOCUS),
    ));

    // Hiding a 24-child panel while only 3 nodes are mapped hits the prune_steps budget and sweeps
    // NodeIdMap, clearing target_id's focus and keeping keep_id and move_id.
    let mut hidden_panel = Node::new(Role::Group);
    hidden_panel.set_children(panel_children);
    hidden_panel.set_hidden();
    let ev = adapter
        .update_if_active(|| inc_update(root_id, vec![(panel_id, hidden_panel)]))
        .expect("hide panel");
    assert!(ev.events().contains(&QueuedEvent::Simple {
        virtual_view_id: target_vvid,
        event_type: EVENT_VIEW_ACCESSIBILITY_FOCUS_CLEARED,
    }));
    assert_eq!(adapter.node_id_for_virtual_view(extra_hidden_vvid), None);
    assert_eq!(adapter.node_id_for_virtual_view(target_vvid), None);
    assert_eq!(adapter.node_id_for_virtual_view(keep_vvid), Some(keep_id));
    assert_eq!(adapter.mapped_node_count(), 2);

    // Reparenting a visible mapped node into an already-hidden subtree prunes it.
    let mut root2 = Node::new(Role::Window);
    root2.set_children(vec![panel_id, keep_id, already_hidden_id]);
    let mut already_hidden2 = Node::new(Role::Group);
    already_hidden2.set_hidden();
    already_hidden2.set_children(vec![move_id]);
    drop(adapter.update_if_active(|| {
        inc_update(
            root_id,
            vec![(root_id, root2), (already_hidden_id, already_hidden2)],
        )
    }));
    assert_eq!(adapter.node_id_for_virtual_view(move_vvid), None);
    assert_eq!(adapter.mapped_node_count(), 1);

    // Replacing the root via a full update prunes removed keep_id and exposes the new root.
    let new_root_id = NodeId(999);
    let new_root = Node::new(Role::Window);
    drop(adapter.update_if_active(|| {
        full_update(new_root_id, new_root_id, vec![(new_root_id, new_root)])
    }));
    assert_eq!(adapter.node_id_for_virtual_view(HOST_VIEW_ID), Some(new_root_id));
    assert_eq!(adapter.node_id_for_virtual_view(keep_vvid), None);
    assert_eq!(adapter.mapped_node_count(), 0);
}

#[test]
fn android_filter_and_parent_helpers_match_reference() {
    fn ref_base(node: &NodeRef<'_>) -> FilterResult {
        if node.is_hidden() {
            return FilterResult::ExcludeSubtree;
        }
        if node.is_focused() {
            return FilterResult::Include;
        }
        if node.is_graft() || matches!(node.role(), Role::GenericContainer | Role::TextRun) {
            return FilterResult::ExcludeNode;
        }
        FilterResult::Include
    }

    fn ref_has_excl_anc(node: &NodeRef<'_>) -> bool {
        let mut cur = node.parent();
        while let Some(anc) = cur {
            if anc.is_root() {
                break;
            }
            if anc.is_hidden() {
                return true;
            }
            if ref_base(&anc) == FilterResult::Include
                && is_clipped_by_scroll_parent(&anc, &ref_base)
            {
                return true;
            }
            cur = anc.parent();
        }
        false
    }

    fn ref_filter(node: &NodeRef<'_>) -> FilterResult {
        if node.is_hidden() {
            return FilterResult::ExcludeSubtree;
        }
        if node.is_focused() {
            return if is_clipped_by_scroll_parent(node, &ref_base) || ref_has_excl_anc(node) {
                FilterResult::ExcludeSubtree
            } else {
                FilterResult::Include
            };
        }
        if node.is_graft() || matches!(node.role(), Role::GenericContainer | Role::TextRun) {
            return if ref_has_excl_anc(node) {
                FilterResult::ExcludeSubtree
            } else {
                FilterResult::ExcludeNode
            };
        }
        if is_clipped_by_scroll_parent(node, &ref_base) || ref_has_excl_anc(node) {
            return FilterResult::ExcludeSubtree;
        }
        FilterResult::Include
    }

    let mut seed = 0x9e37_79b9_7f4a_7c15u64;
    let mut next = || {
        seed ^= seed << 13;
        seed ^= seed >> 7;
        seed ^= seed << 17;
        seed
    };

    for _ in 0..120 {
        let n = (next() % 14 + 1) as usize;
        let mut kids = vec![Vec::new(); n];
        for i in 1..n {
            let p = (next() % i as u64) as usize;
            kids[p].push(NodeId(i as u64));
        }
        let mut nodes = Vec::with_capacity(n);
        for (i, ch) in kids.into_iter().enumerate() {
            let role = match next() % 4 {
                0 => Role::Button,
                1 => Role::GenericContainer,
                2 => Role::TextRun,
                _ => Role::Group,
            };
            let mut node = Node::new(role);
            if next() % 5 == 0 {
                node.set_hidden();
            }
            if next() % 3 == 0 {
                node.set_clips_children();
            }
            if next() % 7 == 0 {
                node.set_tree_id(TreeId(1));
            }
            if next() % 5 != 0 {
                let x0 = (next() % 40) as f64 - 20.0;
                let w = (next() % 15 + 1) as f64;
                node.set_bounds(Rect::new(x0, 0.0, x0 + w, 10.0));
            }
            if !ch.is_empty() {
                node.set_children(ch);
            }
            nodes.push((NodeId(i as u64), node));
        }
        let focus = NodeId(next() % n as u64);
        let tree = A11yTree::new(full_update(NodeId(0), focus, nodes), true);
        for i in 0..n {
            let node = tree.node_by_id(NodeId(i as u64)).expect("node");
            let expected = ref_filter(&node);
            assert_eq!(android_filter(&node), expected);
            assert_eq!(android_filter_with_hidden(&node), (expected, node.is_hidden()));
            assert_eq!(
                android_filtered_parent(&node).map(|p| p.id()),
                node.filtered_parent(&ref_filter).map(|p| p.id()),
            );
            if i == 0 || expected == FilterResult::Include {
                let expected_children: Vec<NodeId> =
                    node.filtered_children(ref_filter).map(|c| c.id()).collect();
                let actual_children: Vec<NodeId> = if node.data().is_hidden() {
                    Vec::new()
                } else {
                    let clip_bbox = (android_filter_local(&node) == FilterResult::Include
                        && node.clips_children())
                    .then(|| node.bounding_box())
                    .flatten();
                    node.filtered_children(move |c| {
                        android_filter_under_exposed_parent(c, clip_bbox)
                    })
                    .map(|c| c.id())
                    .collect()
                };
                assert_eq!(actual_children, expected_children);
                let mut id_map = NodeIdMap::default();
                let _snap = NodeWrapper(&node).snapshot_node_info(&mut id_map);
            }
        }
    }
}

#[test]
fn text_change_diff_matches_utf16_slice_reference() {
    fn ref_diff(old: &str, new: &str) -> Option<(i32, i32, i32)> {
        let old_u16: Vec<u16> = old.encode_utf16().collect();
        let new_u16: Vec<u16> = new.encode_utf16().collect();
        let mut prefix = 0usize;
        while prefix < old_u16.len() && prefix < new_u16.len() && old_u16[prefix] == new_u16[prefix]
        {
            prefix += 1;
        }
        if prefix == old_u16.len() && prefix == new_u16.len() {
            return None;
        }
        let first_diff = prefix as isize;
        let mut old_idx = old_u16.len() as isize - 1;
        let mut new_idx = new_u16.len() as isize - 1;
        while old_idx >= first_diff && new_idx >= first_diff {
            if old_u16[old_idx as usize] != new_u16[new_idx as usize] {
                break;
            }
            old_idx -= 1;
            new_idx -= 1;
        }
        let clamp = |v: isize| v.clamp(0, i32::MAX as isize) as i32;
        Some((
            clamp(first_diff),
            clamp(old_idx - first_diff + 1),
            clamp(new_idx - first_diff + 1),
        ))
    }

    let cases = [
        "",
        "a",
        "é",
        "✨",
        "🚀",
        "😀",
        "😁",
        "\u{10000}",
        "\u{10001}",
        "\u{10400}",
        "\u{10401}",
        "a\u{10000}b",
        "a\u{10400}b",
        "\u{10001}\u{10400}",
        "\u{10400}😀中\u{10000}😀\u{10401}",
        "😀😁\u{10400}\u{10401}",
    ];
    for &old in &cases {
        for &new in &cases {
            assert_eq!(text_change_diff(old, new), ref_diff(old, new), "{old:?} -> {new:?}");
        }
    }

    let big_old = "a".repeat(131_072);
    let mut big_new = big_old.clone();
    big_new.replace_range(65_536..65_537, "Z");
    assert_eq!(text_change_diff(&big_old, &big_new), Some((65_536, 1, 1)));
}

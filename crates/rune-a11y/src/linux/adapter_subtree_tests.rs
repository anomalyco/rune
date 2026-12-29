//! Focused regression tests for Linux AT-SPI2 password masking, child-first scroll retirement,
//! reparenting across hidden transparent wrappers, and non-window root teardown.

use std::sync::{Arc, Mutex};

use crate::model::{Node, NodeId, TreeId, TreeInfo, TreeUpdate, UpdateKind};
use crate::roles::Role;

use super::super::adapter::{EventSink, TestSignal, TreeAdapter, next_adapter_id};
use super::super::context::{ActionHandlerMutex, AppContext};
use super::super::wire::{
    CacheEvent, Event, Interface, NodeIdOrRoot, ObjectEvent, State, WindowBounds,
};
use super::{
    CacheOp, NoOpActionHandler, bounded, build_adapter, cache_ops, text_changes, text_run, update,
    with_children,
};

fn make_scroll(y0: f64, y1: f64, children: &[NodeId]) -> Node {
    let mut scroll = bounded(Role::ScrollView, y0, y1);
    scroll.set_clips_children();
    scroll.set_children(children.to_vec());
    scroll
}

fn is_defunct(sig: &TestSignal, id: NodeId) -> bool {
    matches!(
        sig,
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Node(target),
            event: ObjectEvent::StateChanged(State::Defunct, true),
        }) if *target == id
    )
}

fn is_cache_removed(sig: &TestSignal, id: NodeId) -> bool {
    matches!(sig, TestSignal::Event(Event::Cache(CacheEvent::Removed(target))) if *target == id)
}

fn is_unreg_accessible(sig: &TestSignal, id: NodeId) -> bool {
    matches!(
        sig,
        TestSignal::UnregisterInterfaces { id: target, interfaces }
            if *target == id && interfaces.contains(Interface::Accessible)
    )
}

#[test]
fn password_input_masks_single_and_repeated_characters() {
    let mut pw_empty = Node::new(Role::PasswordInput);
    pw_empty.set_value("raw-secret");
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), pw_empty),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    // Single-character insert and clear must stay masked.
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(1), with_children(Role::PasswordInput, &[NodeId(10)])),
        (NodeId(10), text_run("a")),
    ]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), true, 0, 1, "\u{2022}".to_string())]);

    log.lock().unwrap().clear();
    adapter.update(update(vec![(NodeId(1), Node::new(Role::PasswordInput))]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), false, 0, 1, "\u{2022}".to_string())]);

    // Repeated-character insert and clear must stay masked.
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(1), with_children(Role::PasswordInput, &[NodeId(10)])),
        (NodeId(10), text_run("aaa")),
    ]));
    assert_eq!(
        text_changes(&log),
        vec![(NodeId(1), true, 0, 3, "\u{2022}\u{2022}\u{2022}".to_string())]
    );

    log.lock().unwrap().clear();
    adapter.update(update(vec![(NodeId(1), Node::new(Role::PasswordInput))]));
    assert_eq!(
        text_changes(&log),
        vec![(NodeId(1), false, 0, 3, "\u{2022}\u{2022}\u{2022}".to_string())]
    );

    // Deleting a distinct password down to one character must not reveal the remaining character.
    log.lock().unwrap().clear();
    adapter.update(update(vec![
        (NodeId(1), with_children(Role::PasswordInput, &[NodeId(10)])),
        (NodeId(10), text_run("ab")),
    ]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), true, 0, 2, "\u{2022}\u{2022}".to_string())]);

    log.lock().unwrap().clear();
    adapter.update(update(vec![(NodeId(10), text_run("a"))]));
    assert_eq!(text_changes(&log), vec![(NodeId(1), false, 1, 1, "\u{2022}".to_string())]);
}

#[test]
fn child_first_scroll_update_emits_child_removed_before_retiring_clipped_child() {
    let mut item2 = bounded(Role::Group, 0.0, 20.0);
    item2.set_children(vec![NodeId(12)]);
    let mut item5 = bounded(Role::Group, 60.0, 80.0);
    item5.set_children(vec![NodeId(15)]);
    let items = [NodeId(2), NodeId(3), NodeId(4), NodeId(5)];
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), make_scroll(0.0, 20.0, &items)),
            (NodeId(2), item2),
            (NodeId(12), Node::new(Role::Button)),
            (NodeId(3), bounded(Role::Button, 20.0, 40.0)),
            (NodeId(4), bounded(Role::Button, 40.0, 60.0)),
            (NodeId(5), item5),
            (NodeId(15), Node::new(Role::Button)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    // Place clipped direct child (3) and nested grandchild (12) before the scrolling parent (1).
    let mut btn3 = bounded(Role::Button, 20.0, 40.0);
    btn3.set_label("Row 3");
    let mut btn12 = Node::new(Role::Button);
    btn12.set_label("Nested 12");
    adapter.update(update(vec![
        (NodeId(3), btn3),
        (NodeId(12), btn12),
        (NodeId(1), make_scroll(60.0, 80.0, &items)),
    ]));

    let signals = log.lock().unwrap();
    let pos = |pred: &dyn Fn(&TestSignal) -> bool| signals.iter().position(pred).unwrap();
    let child_rem = |id| {
        pos(&|s| {
            matches!(
                s,
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(NodeId(1)),
                    event: ObjectEvent::ChildRemoved(target),
                }) if *target == id
            )
        })
    };
    let rem3 = child_rem(NodeId(3));
    let def3 = pos(&|s| is_defunct(s, NodeId(3)));
    let cache3 = pos(&|s| is_cache_removed(s, NodeId(3)));
    let unreg3 = pos(&|s| is_unreg_accessible(s, NodeId(3)));
    assert!(rem3 < def3 && def3 < cache3 && cache3 < unreg3);

    let rem2 = child_rem(NodeId(2));
    let def12 = pos(&|s| is_defunct(s, NodeId(12)));
    let cache12 = pos(&|s| is_cache_removed(s, NodeId(12)));
    let cache2 = pos(&|s| is_cache_removed(s, NodeId(2)));
    let unreg2 = pos(&|s| is_unreg_accessible(s, NodeId(2)));
    assert!(rem2 < def12 && def12 < cache12 && cache12 < cache2 && cache2 < unreg2);

    for id in [NodeId(2), NodeId(3), NodeId(12)] {
        assert_eq!(signals.iter().filter(|s| is_defunct(s, id)).count(), 1);
        assert_eq!(signals.iter().filter(|s| is_cache_removed(s, id)).count(), 1);
        assert_eq!(signals.iter().filter(|s| is_unreg_accessible(s, id)).count(), 1);
    }
    drop(signals);

    // If a child moves outside its clipping parent without updating the parent, finish() flushes it.
    let (mut solo_adapter, solo_log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), make_scroll(0.0, 20.0, &[NodeId(2)])),
            (NodeId(2), bounded(Role::Button, 0.0, 20.0)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    solo_log.lock().unwrap().clear();
    solo_adapter.update(update(vec![(NodeId(2), bounded(Role::Button, 100.0, 120.0))]));
    assert_eq!(cache_ops(&solo_log), vec![CacheOp::Removed(NodeId(2))]);
}

#[test]
fn hiding_generic_container_does_not_retire_reparented_visible_child() {
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2)])),
            (NodeId(1), with_children(Role::GenericContainer, &[NodeId(3), NodeId(4), NodeId(5)])),
            (NodeId(2), Node::new(Role::Group)),
            (NodeId(3), Node::new(Role::Button)),
            (NodeId(4), with_children(Role::Group, &[NodeId(6), NodeId(7)])),
            (NodeId(5), Node::new(Role::Button)),
            (NodeId(6), Node::new(Role::Button)),
            (NodeId(7), Node::new(Role::Button)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    // Hide wrapper (1) while reparenting direct child (3) and grandchild (6) into visible group (2).
    let mut hidden_wrap = with_children(Role::GenericContainer, &[NodeId(4), NodeId(5)]);
    hidden_wrap.set_hidden();
    adapter.update(update(vec![
        (NodeId(1), hidden_wrap),
        (NodeId(4), with_children(Role::Group, &[NodeId(7)])),
        (NodeId(2), with_children(Role::Group, &[NodeId(3), NodeId(6)])),
    ]));

    assert_eq!(
        cache_ops(&log),
        vec![CacheOp::Removed(NodeId(7)), CacheOp::Removed(NodeId(4)), CacheOp::Removed(NodeId(5))]
    );
    let signals = log.lock().unwrap();
    for moved in [NodeId(3), NodeId(6)] {
        assert!(!signals.iter().any(|s| is_defunct(s, moved)));
        assert!(!signals.iter().any(|s| is_cache_removed(s, moved)));
        assert!(!signals.iter().any(|s| matches!(s, TestSignal::UnregisterInterfaces { id, .. } if *id == moved)));
    }
}

#[test]
fn dropping_non_window_root_skips_window_destroyed() {
    let dialog_log = Arc::new(Mutex::new(Vec::new()));
    let dialog_app = AppContext::new(None);
    let dialog = TreeAdapter::new(
        next_adapter_id(),
        &dialog_app,
        EventSink::Test(Arc::clone(&dialog_log)),
        TreeUpdate {
            nodes: vec![
                (NodeId(0), with_children(Role::Dialog, &[NodeId(1)])),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(1),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    dialog_log.lock().unwrap().clear();
    drop(dialog);

    let dialog_signals = dialog_log.lock().unwrap();
    assert!(!dialog_signals.iter().any(|s| matches!(
        s,
        TestSignal::Event(Event::Object {
            target: NodeIdOrRoot::Root,
            event: ObjectEvent::ChildRemoved(_),
        })
    )));
    assert!(dialog_signals.iter().any(|s| is_defunct(s, NodeId(1))));
    assert!(dialog_signals.iter().any(|s| is_unreg_accessible(s, NodeId(0))));
    drop(dialog_signals);
    assert_eq!(cache_ops(&dialog_log), vec![CacheOp::Removed(NodeId(1)), CacheOp::Removed(NodeId(0))]);

    let (window, window_log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), Node::new(Role::Button)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    window_log.lock().unwrap().clear();
    drop(window);

    let window_signals = window_log.lock().unwrap();
    let destroyed = window_signals
        .iter()
        .position(|s| {
            matches!(
                s,
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Root,
                    event: ObjectEvent::ChildRemoved(NodeId(0)),
                })
            )
        })
        .unwrap();
    let first_defunct = window_signals.iter().position(|s| is_defunct(s, NodeId(1))).unwrap();
    assert!(destroyed < first_defunct);
}

#[test]
fn blurring_focused_clipped_child_retires_deferred_node() {
    let log = Arc::new(Mutex::new(Vec::new()));
    let app_context = AppContext::new(None);
    let mut adapter = TreeAdapter::new(
        next_adapter_id(),
        &app_context,
        EventSink::Test(Arc::clone(&log)),
        TreeUpdate {
            nodes: vec![
                (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
                (NodeId(1), make_scroll(0.0, 20.0, &[NodeId(2)])),
                (NodeId(2), bounded(Role::Button, 100.0, 120.0)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(2),
            kind: UpdateKind::Full,
        },
        true,
        WindowBounds::default(),
        Arc::new(ActionHandlerMutex::new(NoOpActionHandler)),
    );
    log.lock().unwrap().clear();

    adapter.update_window_focus_state(false);

    let signals = log.lock().unwrap();
    assert_eq!(signals.iter().filter(|s| is_defunct(s, NodeId(2))).count(), 1);
    assert_eq!(signals.iter().filter(|s| is_cache_removed(s, NodeId(2))).count(), 1);
    assert_eq!(signals.iter().filter(|s| is_unreg_accessible(s, NodeId(2))).count(), 1);
}

#[test]
fn document_offscreen_rows_keep_visible_and_omit_showing_until_onscreen() {
    use crate::A11yTree;

    use super::super::wrapper::NodeWrapper;

    let mut doc = bounded(Role::Document, 0.0, 20.0);
    doc.set_clips_children();
    doc.set_children(vec![
        NodeId(10),
        NodeId(11),
        NodeId(12),
        NodeId(13),
        NodeId(14),
        NodeId(15),
    ]);
    let mut root = bounded(Role::Window, 0.0, 200.0);
    root.set_children(vec![NodeId(1)]);

    let initial = TreeUpdate {
        nodes: vec![
            (NodeId(0), root),
            (NodeId(1), doc),
            (NodeId(10), bounded(Role::Paragraph, -40.0, -20.0)),
            (NodeId(11), bounded(Role::Paragraph, -20.0, 0.0)),
            (NodeId(12), bounded(Role::Paragraph, 0.0, 20.0)),
            (NodeId(13), bounded(Role::Paragraph, 20.0, 40.0)),
            (NodeId(14), bounded(Role::Paragraph, 40.0, 60.0)),
            (NodeId(15), Node::new(Role::Label)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };

    let tree = A11yTree::new(initial.clone(), false);
    for (raw, want_showing) in [
        (10, false),
        (11, false),
        (12, true),
        (13, false),
        (14, false),
        (15, true),
    ] {
        let node = tree.node_by_id(NodeId(raw)).unwrap();
        let st = NodeWrapper(&node).state(true);
        assert!(st.contains(State::Visible), "node {raw} stays Visible");
        assert_eq!(
            st.contains(State::Showing),
            want_showing,
            "node {raw} Showing"
        );
    }

    // Synthetic unbounded tree (no bounds on root or node) keeps both Visible and Showing.
    let unbounded_tree = A11yTree::new(
        TreeUpdate {
            nodes: vec![
                (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
                (NodeId(1), Node::new(Role::Button)),
            ],
            tree: Some(TreeInfo::new(NodeId(0))),
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Full,
        },
        false,
    );
    let synthetic = unbounded_tree.node_by_id(NodeId(1)).unwrap();
    let synthetic_state = NodeWrapper(&synthetic).state(true);
    assert!(synthetic_state.contains(State::Visible));
    assert!(synthetic_state.contains(State::Showing));

    // Moving a distant offscreen document row into view and back emits StateChanged(Showing, ...).
    let (mut adapter, log) = build_adapter(initial);
    log.lock().unwrap().clear();

    let has_showing_change = |want: bool| {
        log.lock().unwrap().iter().any(|sig| {
            matches!(
                sig,
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(NodeId(10)),
                    event: ObjectEvent::StateChanged(State::Showing, active),
                }) if *active == want
            )
        })
    };

    adapter.update(update(vec![(
        NodeId(10),
        bounded(Role::Paragraph, 0.0, 20.0),
    )]));
    assert!(
        has_showing_change(true),
        "expected StateChanged(Showing, true)"
    );
    log.lock().unwrap().clear();

    adapter.update(update(vec![(
        NodeId(10),
        bounded(Role::Paragraph, -40.0, -20.0),
    )]));
    assert!(
        has_showing_change(false),
        "expected StateChanged(Showing, false)"
    );
}

#[test]
fn fx_backed_selection_coalescing_and_dbus_encoded_maps_preserve_results() {
    use rune_dbus::EncodedBody;

    use super::super::wire::RelationType;

    let mut doc = with_children(Role::Document, &[NodeId(2), NodeId(3)]);
    doc.set_label("Spec");
    doc.set_url("https://example.com");

    let mut menu = with_children(Role::Menu, &[NodeId(4), NodeId(5)]);
    menu.set_placeholder("pick");
    menu.push_controlled(NodeId(3));

    let mut item_a = Node::new(Role::MenuItem);
    item_a.set_selected(false);
    let mut item_b = Node::new(Role::MenuItem);
    item_b.set_selected(false);

    let initial = TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), doc),
            (NodeId(2), menu),
            (NodeId(3), Node::new(Role::Button)),
            (NodeId(4), item_a),
            (NodeId(5), item_b),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let (mut adapter, log) = build_adapter(initial);
    log.lock().unwrap().clear();

    // Selecting two items in one update must coalesce into a single `SelectionChanged` on `Menu`.
    let mut sel_a = Node::new(Role::MenuItem);
    sel_a.set_selected(true);
    let mut sel_b = Node::new(Role::MenuItem);
    sel_b.set_selected(true);
    adapter.update(update(vec![(NodeId(4), sel_a), (NodeId(5), sel_b)]));
    let selection_events = log
        .lock()
        .unwrap()
        .iter()
        .filter(|sig| {
            matches!(
                sig,
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(NodeId(2)),
                    event: ObjectEvent::SelectionChanged,
                })
            )
        })
        .count();
    assert_eq!(selection_events, 1);

    let doc_attrs = adapter.platform_node(NodeId(1)).document_attributes().unwrap();
    assert_eq!(doc_attrs.get("Title").map(String::as_str), Some("Spec"));
    assert_eq!(doc_attrs.get("URI").map(String::as_str), Some("https://example.com"));
    assert_eq!(
        adapter.platform_node(NodeId(1)).document_attribute_value("title").unwrap(),
        "Spec"
    );
    EncodedBody::encode(&(doc_attrs,)).expect("document_attributes must encode for D-Bus");

    let menu_attrs = adapter.platform_node(NodeId(2)).attributes().unwrap();
    assert_eq!(menu_attrs.get("placeholder-text").map(String::as_str), Some("pick"));
    EncodedBody::encode(&(menu_attrs,)).expect("attributes must encode for D-Bus");

    let rels = adapter.platform_node(NodeId(2)).relation_set(|id| id).unwrap();
    assert_eq!(rels.get(&RelationType::ControllerFor).map(Vec::as_slice), Some(&[NodeId(3)][..]));
}

#[test]
fn application_role_maps_to_embedded_78_not_application_75() {
    use super::super::wire::AtspiRole;

    let (adapter, _log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1)])),
            (NodeId(1), Node::new(Role::Application)),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });
    assert_eq!(adapter.platform_node(NodeId(1)).role().unwrap(), AtspiRole::Embedded);
    assert_eq!(AtspiRole::Embedded as u32, 78);
    assert_eq!(adapter.platform_root().role(), AtspiRole::Application);
    assert_eq!(AtspiRole::Application as u32, 75);
}

#[test]
fn popup_menu_emits_showing_after_registration_and_before_defunct() {
    let mut root = bounded(Role::Window, 0.0, 300.0);
    root.set_children(vec![NodeId(1)]);
    let field = bounded(Role::Button, 0.0, 40.0);
    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![(NodeId(0), root), (NodeId(1), field)],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: UpdateKind::Full,
    });
    log.lock().unwrap().clear();

    // Open a menu containing a menu item, alongside a plain non-popup button.
    let mut root_open = bounded(Role::Window, 0.0, 300.0);
    root_open.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let plain_btn = bounded(Role::Button, 40.0, 80.0);
    let mut menu = bounded(Role::Menu, 0.0, 100.0);
    menu.set_label("Menu");
    menu.set_children(vec![NodeId(4)]);
    let mut item = bounded(Role::MenuItem, 0.0, 30.0);
    item.set_label("Open");
    adapter.update(update(vec![
        (NodeId(0), root_open),
        (NodeId(2), plain_btn),
        (NodeId(3), menu),
        (NodeId(4), item),
    ]));

    let showing_pos = |sigs: &[TestSignal], id: NodeId, want: bool| {
        sigs.iter().position(|sig| {
            matches!(
                sig,
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(t),
                    event: ObjectEvent::StateChanged(State::Showing, active),
                }) if *t == id && *active == want
            )
        })
    };
    let reg_pos = |sigs: &[TestSignal], id: NodeId| {
        sigs.iter().position(|sig| {
            matches!(sig, TestSignal::RegisterInterfaces { id: t, .. } if *t == id)
        })
    };

    {
        let sigs = log.lock().unwrap();
        let menu_reg = reg_pos(&sigs, NodeId(3)).expect("menu registered");
        let item_reg = reg_pos(&sigs, NodeId(4)).expect("item registered");
        let child_add = sigs
            .iter()
            .position(|sig| {
                matches!(
                    sig,
                    TestSignal::Event(Event::Object {
                        target: NodeIdOrRoot::Node(NodeId(0)),
                        event: ObjectEvent::ChildAdded(_, NodeId(3)),
                    })
                )
            })
            .expect("menu ChildAdded");
        let menu_show = showing_pos(&sigs, NodeId(3), true).expect("menu showing=1");
        let item_show = showing_pos(&sigs, NodeId(4), true).expect("item showing=1");
        assert!(menu_show > menu_reg && menu_show > item_reg && menu_show > child_add);
        assert!(item_show > item_reg && item_show > child_add);
        assert_eq!(showing_pos(&sigs, NodeId(2), true), None, "plain button must not emit showing");
    }
    log.lock().unwrap().clear();

    // Close (remove) the menu and the plain button.
    let mut root_closed = bounded(Role::Window, 0.0, 300.0);
    root_closed.set_children(vec![NodeId(1)]);
    adapter.update(update(vec![(NodeId(0), root_closed)]));

    {
        let sigs = log.lock().unwrap();
        let menu_hide = showing_pos(&sigs, NodeId(3), false).expect("menu showing=0");
        let menu_defunct = sigs.iter().position(|s| is_defunct(s, NodeId(3))).expect("menu defunct");
        let item_hide = showing_pos(&sigs, NodeId(4), false).expect("item showing=0");
        let item_defunct = sigs.iter().position(|s| is_defunct(s, NodeId(4))).expect("item defunct");
        assert!(menu_hide < menu_defunct);
        assert!(item_hide < item_defunct);
        assert_eq!(showing_pos(&sigs, NodeId(2), false), None, "plain button must not emit showing=0");
    }
}

#[test]
fn expandable_and_expanded_states_report_bits_and_emit_state_changed() {
    use super::encode_single;
    use super::super::wire::StateSet;

    assert_eq!(State::Expandable as u8, 9);
    assert_eq!(State::Expanded as u8, 10);
    assert_eq!(State::Expandable.to_static_str(), "expandable");
    assert_eq!(State::Expanded.to_static_str(), "expanded");
    assert_eq!(
        encode_single(&StateSet::from(State::Expandable)),
        &[8, 0, 0, 0, 0, 2, 0, 0, 0, 0, 0, 0]
    );
    assert_eq!(
        encode_single(&(StateSet::from(State::Expandable) | StateSet::from(State::Expanded))),
        &[8, 0, 0, 0, 0, 6, 0, 0, 0, 0, 0, 0]
    );

    let button = |expanded: Option<bool>| {
        let mut node = Node::new(Role::Button);
        if let Some(value) = expanded {
            node.set_expanded(value);
        }
        node
    };
    let mut tree_item = Node::new(Role::TreeItem);
    tree_item.set_expanded(false);

    let (mut adapter, log) = build_adapter(TreeUpdate {
        nodes: vec![
            (NodeId(0), with_children(Role::Window, &[NodeId(1), NodeId(2), NodeId(3), NodeId(4)])),
            (NodeId(1), button(None)),
            (NodeId(2), button(Some(false))),
            (NodeId(3), button(Some(true))),
            (NodeId(4), tree_item),
        ],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    });

    let plain = adapter.platform_node(NodeId(1)).state();
    assert!(!plain.contains(State::Expandable));
    assert!(!plain.contains(State::Expanded));

    let collapsed = adapter.platform_node(NodeId(2)).state();
    assert!(collapsed.contains(State::Expandable));
    assert!(!collapsed.contains(State::Expanded));
    assert_eq!(collapsed.bits() & ((1 << 9) | (1 << 10)), 1 << 9);

    let expanded = adapter.platform_node(NodeId(3)).state();
    assert!(expanded.contains(State::Expandable));
    assert!(expanded.contains(State::Expanded));
    assert_eq!(expanded.bits() & ((1 << 9) | (1 << 10)), (1 << 9) | (1 << 10));
    assert_eq!(adapter.platform_node(NodeId(3)).cache_node().unwrap().states, expanded);

    let row = adapter.platform_node(NodeId(4)).state();
    assert!(row.contains(State::Expandable));
    assert!(!row.contains(State::Expanded));

    let take_expand_events = |log: &Arc<Mutex<Vec<TestSignal>>>, id: NodeId| {
        let mut sigs = log.lock().unwrap();
        let events: Vec<(State, bool)> = sigs
            .iter()
            .filter_map(|sig| match sig {
                TestSignal::Event(Event::Object {
                    target: NodeIdOrRoot::Node(t),
                    event: ObjectEvent::StateChanged(state, active),
                }) if *t == id && matches!(state, State::Expandable | State::Expanded) => {
                    Some((*state, *active))
                }
                _ => None,
            })
            .collect();
        sigs.clear();
        events
    };
    log.lock().unwrap().clear();

    // Collapsed -> expanded emits only StateChanged(Expanded, true).
    adapter.update(update(vec![(NodeId(2), button(Some(true)))]));
    assert_eq!(take_expand_events(&log, NodeId(2)), vec![(State::Expanded, true)]);
    let now_open = adapter.platform_node(NodeId(2)).state();
    assert!(now_open.contains(State::Expandable) && now_open.contains(State::Expanded));

    // Unchanged expanded state emits nothing.
    adapter.update(update(vec![(NodeId(2), button(Some(true)))]));
    assert!(take_expand_events(&log, NodeId(2)).is_empty());

    // Expanded -> collapsed emits only StateChanged(Expanded, false).
    adapter.update(update(vec![(NodeId(2), button(Some(false)))]));
    assert_eq!(take_expand_events(&log, NodeId(2)), vec![(State::Expanded, false)]);
    let now_closed = adapter.platform_node(NodeId(2)).state();
    assert!(now_closed.contains(State::Expandable) && !now_closed.contains(State::Expanded));

    // Collapsed -> unset clears Expandable.
    adapter.update(update(vec![(NodeId(2), button(None))]));
    assert_eq!(take_expand_events(&log, NodeId(2)), vec![(State::Expandable, false)]);
    let now_plain = adapter.platform_node(NodeId(2)).state();
    assert!(!now_plain.contains(State::Expandable) && !now_plain.contains(State::Expanded));

    // Unset -> expanded emits both Expandable and Expanded.
    adapter.update(update(vec![(NodeId(2), button(Some(true)))]));
    assert_eq!(
        take_expand_events(&log, NodeId(2)),
        vec![(State::Expandable, true), (State::Expanded, true)]
    );
}

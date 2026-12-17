//! Host-side unit tests for Android TalkBack custom actions, collection/item info, and pane
//! titles (`a11y::android::semantics` + `AndroidTreeIndex`).

use rune_a11y::{
    Action, ActionData, CustomAction, Node, NodeId, Orientation, Rect, Role, TreeId, TreeInfo,
    TreeUpdate,
};
use rune_json::Value;

use crate::{AccessibilityLink, Cx, El, Env, Runtime, ScrollSpec, col, el, row, text};

use super::focusable::{AndroidTreeIndex, FLAG_HEADING, FLAG_SCREEN_READER_FOCUSABLE, NodeQuery};
use super::semantics::{
    AndroidCollectionInfo, AndroidCollectionItemInfo, COLLECTION_COUNT_UNKNOWN,
    CONTENT_CHANGE_TYPE_PANE_APPEARED, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED,
    CONTENT_CHANGE_TYPE_PANE_TITLE, CUSTOM_ACTION_ID_MASK, CUSTOM_ACTION_ID_PREFIX,
    CustomActionIdMap, FOCUS_ACCESSIBILITY, FOCUS_INPUT, FOCUS_NONE, HOST_VIEW_ID,
    SELECTION_MODE_MULTIPLE, SELECTION_MODE_NONE, SELECTION_MODE_SINGLE, custom_actions_for_node,
    is_custom_action_id, pane_title_for_node, resolve_custom_action_request,
};

const RUNE_VIEW_KT: &str =
    include_str!("../../../android/src/main/java/dev/rune/RuneView.kt");

fn tree(root: NodeId, focus: NodeId, nodes: Vec<(NodeId, Node)>) -> TreeUpdate {
    TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(root)),
        tree_id: TreeId::ROOT,
        focus,
        kind: rune_a11y::UpdateKind::Full,
    }
}

fn id_by_key(update: &TreeUpdate, key: &str) -> NodeId {
    update
        .nodes
        .iter()
        .find(|(_, n)| n.author_id() == Some(key))
        .map(|(id, _)| *id)
        .unwrap_or_else(|| panic!("missing node with key {key:?}"))
}

#[test]
fn custom_action_ids_never_collide_with_android_standard_or_framework_actions() {
    // Representative AccessKit FNV-1a hashes, including edge values that would fail Android's
    // `AccessibilityAction(int, CharSequence)` check (`(id & 0xFF00_0000) == 0 && bitCount != 1`)
    // or collide with `android.R.id.accessibilityAction*` (`0x01xxxxxx`).
    let samples = [
        0, 1, 3, 16, 64, 128, 4096, 8192, 131_072, 0x00FF_FFFF,
        0x0102_0036, 0x0102_003d, 0x0102_005e, 0x7F00_0001, -1, i32::MIN, i32::MAX,
    ];
    let mut id_map = CustomActionIdMap::new();
    let mut seen = rune_core::fx::FxHashSet::default();
    for ak_id in samples {
        let android_id = id_map.get_or_assign(ak_id).expect("custom action id assigned");
        assert!(seen.insert(android_id), "distinct AccessKit IDs must get distinct Android IDs");
        assert_eq!(id_map.get_or_assign(ak_id), Some(android_id), "mapping must be idempotent");
        assert_eq!(id_map.android_id(ak_id), Some(android_id));
        assert_eq!(id_map.custom_id(android_id), Some(ak_id));
        assert!(is_custom_action_id(android_id), "mapped id must be in custom namespace");
        assert!(android_id > 0, "mapped id {android_id:#x} must be positive");
        assert_eq!(
            android_id & !CUSTOM_ACTION_ID_MASK,
            CUSTOM_ACTION_ID_PREFIX,
            "mapped id {android_id:#x} must use 0x3F prefix"
        );
        // Android's AccessibilityAction constructor guard: top byte must be non-zero.
        assert_ne!(android_id & (0xFF00_0000_u32 as i32), 0);
    }

    // Legacy single-bit standard actions (1 << 0 .. 1 << 30) are never classified as custom.
    for bit in 0..31 {
        assert!(!is_custom_action_id(1 << bit));
    }
    // Android framework resource actions (`0x01xxxxxx`) and app `R.id.*` (`0x7Fxxxxxx`) are not
    // classified as Rune custom actions.
    for standard in [0, -1, 0x0102_0036, 0x0102_003d, 0x0102_0054, 0x0102_005e, 0x7F08_0001] {
        assert!(!is_custom_action_id(standard));
        assert_eq!(id_map.custom_id(standard), None);
    }
}

#[test]
fn custom_actions_preserve_stable_ids_across_reordering_and_refuse_when_full() {
    // IDs that would collide under 24-bit folding must still get distinct, order-independent IDs.
    let mut id_map = CustomActionIdMap::new();
    let mut n = Node::new(Role::ListItem);
    n.add_action(Action::CustomAction);
    n.set_custom_actions(vec![
        CustomAction { id: 0x0000_0042, description: "Pin".to_owned() },
        CustomAction { id: 0x0100_0043, description: "Archive".to_owned() },
        CustomAction { id: 0x0200_0040, description: "Mute".to_owned() },
        CustomAction { id: 0x0000_0099, description: "   ".to_owned() },
    ]);

    let first = custom_actions_for_node(&n, &mut id_map);
    assert_eq!(first.len(), 3, "blank description is skipped");
    let (pin_id, archive_id, mute_id) = (first[0].android_id, first[1].android_id, first[2].android_id);
    assert_ne!(pin_id, archive_id);
    assert_ne!(pin_id, mute_id);
    assert_ne!(archive_id, mute_id);

    // Reorder actions completely: every action must preserve its previously advertised Android ID.
    n.set_custom_actions(vec![
        CustomAction { id: 0x0200_0040, description: "Mute".to_owned() },
        CustomAction { id: 0x0100_0043, description: "Archive".to_owned() },
        CustomAction { id: 0x0000_0042, description: "Pin".to_owned() },
    ]);
    let reordered = custom_actions_for_node(&n, &mut id_map);
    assert_eq!(reordered.len(), 3);
    assert_eq!((reordered[0].label.as_str(), reordered[0].android_id), ("Mute", mute_id));
    assert_eq!((reordered[1].label.as_str(), reordered[1].android_id), ("Archive", archive_id));
    assert_eq!((reordered[2].label.as_str(), reordered[2].android_id), ("Pin", pin_id));

    let req_pin = resolve_custom_action_request(NodeId(42), &n, pin_id, &id_map).expect("pin routes");
    assert_eq!(req_pin.action, Action::CustomAction);
    assert_eq!(req_pin.target_tree, TreeId::ROOT);
    assert_eq!(req_pin.target_node, NodeId(42));
    assert_eq!(req_pin.data, Some(ActionData::CustomAction(0x0000_0042)));
    assert_eq!(
        resolve_custom_action_request(NodeId(42), &n, archive_id, &id_map).and_then(|r| r.data),
        Some(ActionData::CustomAction(0x0100_0043)),
    );
    assert_eq!(
        resolve_custom_action_request(NodeId(42), &n, mute_id, &id_map).and_then(|r| r.data),
        Some(ActionData::CustomAction(0x0200_0040)),
    );
    assert!(resolve_custom_action_request(NodeId(42), &n, 16, &id_map).is_none());

    // Disabled node exposes no custom actions and refuses dispatch.
    n.set_disabled();
    assert!(custom_actions_for_node(&n, &mut id_map).is_empty());
    assert!(resolve_custom_action_request(NodeId(42), &n, pin_id, &id_map).is_none());

    // AndroidTreeIndex preserves custom action IDs across tree updates that reorder actions.
    let mut r = Node::new(Role::Window);
    r.set_children(vec![NodeId(10)]);
    let mut item = Node::new(Role::ListItem);
    item.add_action(Action::CustomAction);
    item.set_custom_actions(vec![
        CustomAction { id: 0x0000_0042, description: "Pin".to_owned() },
        CustomAction { id: 0x0100_0043, description: "Archive".to_owned() },
    ]);
    let mut idx = AndroidTreeIndex::default();
    idx.apply_update(&tree(NodeId(1), NodeId(1), vec![(NodeId(1), r.clone()), (NodeId(10), item.clone())]));
    let before = idx.semantics_for_node(NodeId(10)).custom_actions;
    item.set_custom_actions(vec![
        CustomAction { id: 0x0100_0043, description: "Archive".to_owned() },
        CustomAction { id: 0x0000_0042, description: "Pin".to_owned() },
    ]);
    idx.apply_update(&tree(NodeId(1), NodeId(1), vec![(NodeId(1), r), (NodeId(10), item)]));
    let after = idx.semantics_for_node(NodeId(10)).custom_actions;
    assert_eq!(after[0].android_id, before[1].android_id);
    assert_eq!(after[1].android_id, before[0].android_id);
    assert_eq!(
        idx.resolve_custom_action_for_node(NodeId(10), before[0].android_id).and_then(|req| req.data),
        Some(ActionData::CustomAction(0x0000_0042)),
    );

    // Exhaustion: once capacity is full, unseen IDs are cleanly skipped without duplicates.
    let mut capped = CustomActionIdMap::with_capacity(2);
    let mut capped_node = Node::new(Role::ListItem);
    capped_node.add_action(Action::CustomAction);
    capped_node.set_custom_actions(vec![
        CustomAction { id: 10, description: "One".to_owned() },
        CustomAction { id: 20, description: "Two".to_owned() },
        CustomAction { id: 30, description: "Three".to_owned() },
    ]);
    let bounded = custom_actions_for_node(&capped_node, &mut capped);
    assert_eq!(bounded.len(), 2, "unseen action beyond capacity is cleanly skipped");
    assert_ne!(bounded[0].android_id, bounded[1].android_id);
    assert_eq!(capped.get_or_assign(10), Some(bounded[0].android_id));
    assert_eq!(capped.get_or_assign(30), None);
}

#[test]
fn runtime_custom_actions_query_and_dispatch_end_to_end() {
    #[derive(Default)]
    struct State {
        log: Vec<&'static str>,
    }

    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().w(360.0).h(200.0).child(
            col().key("rows").role("list").child(
                row()
                    .key("row-1")
                    .role("listitem")
                    .label("Message one")
                    .focusable(true)
                    .w(360.0)
                    .h(48.0)
                    .a11y_action("open", "Open", |s: &mut State, _| s.log.push("open"))
                    .a11y_action("delete", "Delete", |s: &mut State, _| s.log.push("delete"))
                    .child(text("Message one")),
            ),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let update = link.service(&mut rt, "Inbox").expect("initial a11y tree");

    let mut index = AndroidTreeIndex::default();
    let initial_pane_events = index.apply_update_and_pane_events(&update);
    assert!(initial_pane_events.is_empty());

    let row_id = id_by_key(&update, "row-1");
    let row_bounds = index.indexed_bounds(row_id).expect("row bounds");

    // Simulate TalkBack calling `createAccessibilityNodeInfo(virtualViewId = 7)`.
    let sem = index.semantics_for_query(
        Some(7),
        FOCUS_NONE,
        &NodeQuery {
            class_name: "android.view.View",
            bounds_px: Some(row_bounds),
            content_description: Some("Message one"),
            text: None,
            child_count: 1,
            focusable: true,
            clickable: true,
        },
    );
    assert_eq!(sem.custom_actions.len(), 2);
    assert_eq!(sem.custom_actions[0].label, "Open");
    assert_eq!(sem.custom_actions[1].label, "Delete");
    assert_eq!(
        sem.collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 0,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: false,
            selected: false,
        })
    );

    // Serialized JSON payload contains both custom actions and collection item info.
    let json_str = sem.to_json().expect("non-empty semantics json");
    let parsed: Value = rune_json::parse_owned(&json_str).expect("valid json");
    assert_eq!(parsed["a"].as_array().map(<[Value]>::len), Some(2));
    assert_eq!(parsed["a"][0][1].as_str(), Some("Open"));
    assert_eq!(parsed["a"][1][1].as_str(), Some("Delete"));
    assert_eq!(parsed["i"][0].as_i64(), Some(0));

    // Simulate TalkBack invoking `performAction(virtualViewId = 7, delete_android_id)`.
    let delete_android_id = sem.custom_actions[1].android_id;
    let request = index
        .resolve_custom_action(7, delete_android_id)
        .expect("custom action routes for mapped virtual view");
    assert_eq!(request.target_node, row_id);
    assert!(index.resolve_custom_action(999, delete_android_id).is_none());
    assert!(index.resolve_custom_action(7, 16).is_none());

    link.queue_action(request);
    assert!(
        link.receive_core(rt.core_mut(), "Inbox"),
        "queued custom action accepted by runtime"
    );
    rt.frame(0.016);
    assert_eq!(rt.state.log, vec!["delete"]);

    // `findFocus(FOCUS_ACCESSIBILITY)` reuses the cached virtual view ID.
    index.set_accessibility_focus(Some(7));
    let focused_sem = index.semantics_for_query(
        None,
        FOCUS_ACCESSIBILITY,
        &NodeQuery {
            class_name: "android.view.View",
            bounds_px: None,
            content_description: None,
            text: None,
            child_count: 0,
            focusable: true,
            clickable: true,
        },
    );
    assert_eq!(focused_sem.custom_actions.len(), 2);
}

#[test]
fn collection_info_and_item_positions_cover_lists_virtual_lists_tabs_trees_and_tables() {
    // 1. Plain List with a Heading divider + 3 ListItems (divider is excluded from count/index).
    let mut root = Node::new(Role::Window);
    root.set_label("Demo");
    root.set_children(vec![NodeId(10), NodeId(20), NodeId(30), NodeId(40)]);

    let mut list = Node::new(Role::List);
    list.set_children(vec![NodeId(11), NodeId(12), NodeId(13), NodeId(14)]);
    let mut divider = Node::new(Role::Heading);
    divider.set_label("Today");
    let mut li0 = Node::new(Role::ListItem);
    li0.set_label("Alpha");
    let mut li1 = Node::new(Role::ListItem);
    li1.set_label("Beta");
    li1.set_selected(true);
    let mut li2 = Node::new(Role::ListItem);
    li2.set_label("Gamma");

    // 2. Horizontal TabList (3 tabs, 2nd selected).
    let mut tabs = Node::new(Role::TabList);
    tabs.set_children(vec![NodeId(21), NodeId(22), NodeId(23)]);
    let mut tab0 = Node::new(Role::Tab);
    tab0.set_label("All");
    let mut tab1 = Node::new(Role::Tab);
    tab1.set_label("Unread");
    tab1.set_selected(true);
    let mut tab2 = Node::new(Role::Tab);
    tab2.set_label("Starred");

    // 3. Multiselectable Tree.
    let mut tree_node = Node::new(Role::Tree);
    tree_node.set_multiselectable();
    tree_node.set_size_of_set(5);
    tree_node.set_children(vec![NodeId(31)]);
    let mut ti0 = Node::new(Role::TreeItem);
    ti0.set_label("src");
    ti0.set_position_in_set(2);

    // 4. Table with RowGroup, ColumnHeader, RowHeader, and merged Cell.
    let mut table = Node::new(Role::Table);
    table.set_row_count(2);
    table.set_column_count(3);
    table.set_children(vec![NodeId(41), NodeId(42)]);

    let mut rg_head = Node::new(Role::RowGroup);
    rg_head.set_children(vec![NodeId(43)]);
    let mut r_head = Node::new(Role::Row);
    r_head.set_children(vec![NodeId(44), NodeId(45)]);
    let mut ch0 = Node::new(Role::ColumnHeader);
    ch0.set_label("Name");
    let mut ch1 = Node::new(Role::ColumnHeader);
    ch1.set_label("Value");
    ch1.set_column_span(2);

    let mut rg_body = Node::new(Role::RowGroup);
    rg_body.set_children(vec![NodeId(46)]);
    let mut r_body = Node::new(Role::Row);
    r_body.set_children(vec![NodeId(47), NodeId(48)]);
    let mut rh0 = Node::new(Role::RowHeader);
    rh0.set_label("CPU");
    let mut cell1 = Node::new(Role::Cell);
    cell1.set_label("42%");
    cell1.set_column_span(2);
    cell1.set_selected(true);

    let update = tree(
        NodeId(1),
        NodeId(1),
        vec![
            (NodeId(1), root),
            (NodeId(10), list),
            (NodeId(11), divider),
            (NodeId(12), li0),
            (NodeId(13), li1),
            (NodeId(14), li2),
            (NodeId(20), tabs),
            (NodeId(21), tab0),
            (NodeId(22), tab1),
            (NodeId(23), tab2),
            (NodeId(30), tree_node),
            (NodeId(31), ti0),
            (NodeId(40), table),
            (NodeId(41), rg_head),
            (NodeId(42), rg_body),
            (NodeId(43), r_head),
            (NodeId(44), ch0),
            (NodeId(45), ch1),
            (NodeId(46), r_body),
            (NodeId(47), rh0),
            (NodeId(48), cell1),
        ],
    );

    let mut index = AndroidTreeIndex::default();
    index.apply_update(&update);

    // List + items + divider.
    assert_eq!(
        index.semantics_for_node(NodeId(10)).collection,
        Some(AndroidCollectionInfo {
            row_count: 3,
            column_count: 1,
            hierarchical: false,
            selection_mode: SELECTION_MODE_NONE,
        })
    );
    let div_sem = index.semantics_for_node(NodeId(11));
    assert_eq!(div_sem.collection_item, None);
    assert_eq!(div_sem.flags, FLAG_SCREEN_READER_FOCUSABLE | FLAG_HEADING);
    assert_eq!(index.semantics_for_node(NodeId(12)).collection_item.map(|i| i.row_index), Some(0));
    assert_eq!(
        index.semantics_for_node(NodeId(13)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 1,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: false,
            selected: true,
        })
    );
    assert_eq!(index.semantics_for_node(NodeId(14)).collection_item.map(|i| i.row_index), Some(2));

    // Horizontal TabList.
    assert_eq!(
        index.semantics_for_node(NodeId(20)).collection,
        Some(AndroidCollectionInfo {
            row_count: 1,
            column_count: 3,
            hierarchical: false,
            selection_mode: SELECTION_MODE_SINGLE,
        })
    );
    assert_eq!(
        index.semantics_for_node(NodeId(22)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 0,
            row_span: 1,
            column_index: 1,
            column_span: 1,
            heading: false,
            selected: true,
        })
    );

    // Hierarchical multiselectable Tree.
    assert_eq!(
        index.semantics_for_node(NodeId(30)).collection,
        Some(AndroidCollectionInfo {
            row_count: 5,
            column_count: 1,
            hierarchical: true,
            selection_mode: SELECTION_MODE_MULTIPLE,
        })
    );
    assert_eq!(index.semantics_for_node(NodeId(31)).collection_item.map(|i| i.row_index), Some(2));

    // Table with headers and merged cell.
    assert_eq!(
        index.semantics_for_node(NodeId(40)).collection,
        Some(AndroidCollectionInfo {
            row_count: 2,
            column_count: 3,
            hierarchical: false,
            selection_mode: SELECTION_MODE_NONE,
        })
    );
    assert_eq!(index.semantics_for_node(NodeId(43)).collection_item, None, "row with cells defers to cells");
    assert_eq!(
        index.semantics_for_node(NodeId(44)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 0,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: true,
            selected: false,
        })
    );
    assert_eq!(
        index.semantics_for_node(NodeId(45)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 0,
            row_span: 1,
            column_index: 1,
            column_span: 2,
            heading: true,
            selected: false,
        })
    );
    assert_eq!(
        index.semantics_for_node(NodeId(47)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 1,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: true,
            selected: false,
        })
    );
    assert_eq!(
        index.semantics_for_node(NodeId(48)).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 1,
            row_span: 1,
            column_index: 1,
            column_span: 2,
            heading: false,
            selected: true,
        })
    );
}

#[test]
fn runtime_virtual_list_exposes_total_count_and_unknown_size_sentinel() {
    struct State {
        known_total: bool,
    }

    fn view(s: &State, _: &mut Cx<State>) -> El {
        let known = s.known_total;
        col().size(320.0, 200.0).scroll(ScrollSpec::default()).child(
            col()
                .key("vlist")
                .role("list")
                .growth(crate::GrowthSpec::default())
                .virtual_rows(
                    20,
                    40.0,
                    |_: &State, i| format!("row-{i}").into(),
                    |_: &State, i| {
                        el().role("listitem")
                            .label(format!("Item {}", i + 1))
                            .h(40.0)
                    },
                )
                .virtual_row_set_pos(move |i| Some((i + 1, known.then_some(20)))),
        )
    }

    let mut rt = Runtime::new(State { known_total: true }, view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt.frame(0.016);
    let update = rt.accessibility_tree();

    let mut index = AndroidTreeIndex::default();
    index.apply_update(&update);
    let list_id = id_by_key(&update, "vlist");
    let row2_id = id_by_key(&update, "row-2");
    assert_eq!(
        index.semantics_for_node(list_id).collection,
        Some(AndroidCollectionInfo {
            row_count: 20,
            column_count: 1,
            hierarchical: false,
            selection_mode: SELECTION_MODE_NONE,
        })
    );
    assert_eq!(
        index.semantics_for_node(row2_id).collection_item,
        Some(AndroidCollectionItemInfo {
            row_index: 2,
            row_span: 1,
            column_index: 0,
            column_span: 1,
            heading: false,
            selected: false,
        })
    );

    // Unknown total size (`None`) maps to COLLECTION_COUNT_UNKNOWN (-1) rather than mounted count.
    rt.state.known_total = false;
    rt.invalidate();
    rt.frame(0.016);
    let update2 = rt.accessibility_tree();
    index.apply_update(&update2);
    assert_eq!(
        index.semantics_for_node(id_by_key(&update2, "vlist")).collection.map(|c| c.row_count),
        Some(COLLECTION_COUNT_UNKNOWN),
    );
    assert_eq!(
        index.semantics_for_node(id_by_key(&update2, "row-2")).collection_item.map(|i| i.row_index),
        Some(2),
    );
}

#[test]
fn horizontal_list_and_focus_input_lookup_work() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(10)]);
    let mut hlist = Node::new(Role::List);
    hlist.set_orientation(Orientation::Horizontal);
    hlist.set_children(vec![NodeId(11), NodeId(12)]);
    let mut a = Node::new(Role::ListItem);
    a.set_label("First");
    let mut b = Node::new(Role::ListItem);
    b.set_label("Second");
    b.add_action(Action::Focus);
    b.add_action(Action::CustomAction);
    b.set_custom_actions(vec![CustomAction { id: 7, description: "Remove".to_owned() }]);

    let mut index = AndroidTreeIndex::default();
    index.apply_update(&tree(
        NodeId(1),
        NodeId(12),
        vec![(NodeId(1), root), (NodeId(10), hlist), (NodeId(11), a), (NodeId(12), b)],
    ));
    assert_eq!(
        index.semantics_for_node(NodeId(10)).collection,
        Some(AndroidCollectionInfo {
            row_count: 1,
            column_count: 2,
            hierarchical: false,
            selection_mode: SELECTION_MODE_NONE,
        })
    );
    let focused = index.semantics_for_query(
        None,
        FOCUS_INPUT,
        &NodeQuery {
            class_name: "android.view.View",
            bounds_px: None,
            content_description: None,
            text: None,
            child_count: 0,
            focusable: true,
            clickable: false,
        },
    );
    assert_eq!(focused.collection_item.map(|i| i.column_index), Some(1));
    assert_eq!(focused.custom_actions.len(), 1);
    assert_eq!(focused.custom_actions[0].label, "Remove");
}

#[test]
fn pane_titles_and_pane_transition_events_track_sheets_dialogs_and_pages() {
    // Direct helper checks: label, labelled_by, blank, and non-pane roles.
    let mut heading = Node::new(Role::Label);
    heading.set_value("  Confirm delete  ");
    let mut dummy_root = Node::new(Role::Window);
    dummy_root.set_children(vec![NodeId(50)]);
    let direct_tree = rune_a11y::A11yTree::new(
        tree(NodeId(1), NodeId(1), vec![(NodeId(1), dummy_root), (NodeId(50), heading)]),
        true,
    );

    let mut alert = Node::new(Role::AlertDialog);
    alert.set_labelled_by(vec![NodeId(50)]);
    assert_eq!(pane_title_for_node(&alert, &direct_tree).as_deref(), Some("Confirm delete"));

    let mut blank_dialog = Node::new(Role::Dialog);
    blank_dialog.set_label("   ");
    assert_eq!(pane_title_for_node(&blank_dialog, &direct_tree), None);

    let mut group = Node::new(Role::Group);
    group.set_label("Card");
    assert_eq!(pane_title_for_node(&group, &direct_tree), None);

    // Lifecycle transitions across tree updates.
    let mut root1 = Node::new(Role::Window);
    root1.set_label("Inbox");
    let mut index = AndroidTreeIndex::default();
    let ev0 = index.apply_update_and_pane_events(&tree(
        NodeId(1),
        NodeId(1),
        vec![(NodeId(1), root1)],
    ));
    assert!(ev0.is_empty(), "initial activation does not emit transition events");
    assert_eq!(index.semantics_for_node(NodeId(1)).pane_title.as_deref(), Some("Inbox"));

    // 1. Open a sheet/dialog -> CONTENT_CHANGE_TYPE_PANE_APPEARED.
    let mut root2 = Node::new(Role::Window);
    root2.set_label("Inbox");
    root2.set_children(vec![NodeId(90)]);
    let mut sheet = Node::new(Role::Dialog);
    sheet.set_label("Share");
    sheet.set_bounds(Rect::new(0.0, 200.0, 360.0, 600.0));
    let ev1 = index.apply_update_and_pane_events(&TreeUpdate {
        nodes: vec![(NodeId(1), root2.clone()), (NodeId(90), sheet)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(90),
        kind: rune_a11y::UpdateKind::Full,
    });
    assert_eq!(ev1.len(), 1);
    assert_eq!(ev1[0].change_type, CONTENT_CHANGE_TYPE_PANE_APPEARED);
    assert_eq!(ev1[0].title, "Share");
    assert_eq!(ev1[0].class_name, "android.app.Dialog");
    assert_eq!(index.semantics_for_node(NodeId(90)).pane_title.as_deref(), Some("Share"));

    // Map virtual view ID 15 to the open sheet, then rename the sheet -> PANE_TITLE on vvid 15.
    let sheet_sem = index.semantics_for_query(
        Some(15),
        FOCUS_NONE,
        &NodeQuery {
            class_name: "android.app.Dialog",
            bounds_px: Some([0, 200, 360, 600]),
            content_description: Some("Share"),
            text: None,
            child_count: 0,
            focusable: true,
            clickable: false,
        },
    );
    assert_eq!(sheet_sem.pane_title.as_deref(), Some("Share"));

    let mut sheet_renamed = Node::new(Role::Dialog);
    sheet_renamed.set_label("Share link");
    sheet_renamed.set_bounds(Rect::new(0.0, 200.0, 360.0, 600.0));
    let ev2 = index.apply_update_and_pane_events(&TreeUpdate {
        nodes: vec![(NodeId(90), sheet_renamed)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(90),
        kind: rune_a11y::UpdateKind::Incremental,
    });
    assert_eq!(ev2.len(), 1);
    assert_eq!(ev2[0].virtual_view_id, 15);
    assert_eq!(ev2[0].change_type, CONTENT_CHANGE_TYPE_PANE_TITLE);
    assert_eq!(ev2[0].title, "Share link");

    // 2. Dismiss sheet AND navigate page ("Inbox" -> "Settings").
    let mut root3 = Node::new(Role::Window);
    root3.set_label("Settings");
    let ev3 = index.apply_update_and_pane_events(&tree(
        NodeId(1),
        NodeId(1),
        vec![(NodeId(1), root3)],
    ));
    assert_eq!(ev3.len(), 2);
    assert_eq!(ev3[0].virtual_view_id, HOST_VIEW_ID);
    assert_eq!(ev3[0].change_type, CONTENT_CHANGE_TYPE_PANE_TITLE);
    assert_eq!(ev3[0].title, "Settings");
    assert_eq!(ev3[1].change_type, CONTENT_CHANGE_TYPE_PANE_DISAPPEARED);
    assert_eq!(ev3[1].title, "Share link");
}

#[test]
fn identical_sibling_list_rows_dispatch_custom_action_to_exact_targeted_row() {
    #[derive(Default)]
    struct State { log: Vec<&'static str> }

    fn make_row(key: &'static str, tag: &'static str) -> El {
        row().key(key).role("listitem").label("Message").focusable(true).w(360.0).h(48.0)
            .a11y_action("delete", "Delete", move |s: &mut State, _| s.log.push(tag))
            .child(text("Message"))
    }
    fn view(_: &State, _: &mut Cx<State>) -> El {
        col().w(360.0).h(200.0).child(
            col().key("rows").role("list")
                .child(make_row("row-1", "row-1:delete"))
                .child(make_row("row-2", "row-2:delete")),
        )
    }

    let mut rt = Runtime::new(State::default(), view, (360.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    let mut link = AccessibilityLink::new();
    link.activate();
    let update = link.service(&mut rt, "Inbox").expect("initial a11y tree");
    let (row1_id, row2_id) = (id_by_key(&update, "row-1"), id_by_key(&update, "row-2"));
    assert_ne!(row1_id, row2_id);

    let mut index = AndroidTreeIndex::default();
    index.apply_update(&update);
    // Bind row 2 first by exact NodeId, then invoke row 2's custom action: must fire row 2 only.
    index.bind_virtual_view(102, row2_id);
    index.bind_virtual_view(101, row1_id);
    let row2_sem = index.semantics_for_node(row2_id);
    assert_eq!(row2_sem.collection_item.map(|i| i.row_index), Some(1));
    let delete_android_id = row2_sem.custom_actions[0].android_id;

    let req2 = index.resolve_custom_action(102, delete_android_id).expect("row 2 resolves");
    assert_eq!(req2.target_node, row2_id, "must target row 2, never row 1");
    link.queue_action(req2);
    assert!(link.receive_core(rt.core_mut(), "Inbox"));
    rt.frame(0.016);
    assert_eq!(rt.state.log, vec!["row-2:delete"]);

    // Identical sibling rows sharing even identical bounds refuse ambiguous query-only binding.
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(10), NodeId(20)]);
    let mut dup1 = Node::new(Role::ListItem);
    dup1.set_label("Same");
    dup1.set_bounds(Rect::new(0.0, 0.0, 360.0, 48.0));
    dup1.add_action(Action::CustomAction);
    dup1.set_custom_actions(vec![CustomAction { id: 5, description: "Delete".to_owned() }]);
    let mut dup_index = AndroidTreeIndex::default();
    dup_index.apply_update(&tree(
        NodeId(1), NodeId(1), vec![(NodeId(1), root), (NodeId(10), dup1.clone()), (NodeId(20), dup1)],
    ));
    let dup_query = NodeQuery {
        class_name: "android.view.View", bounds_px: Some([0, 0, 360, 48]),
        content_description: Some("Same"), text: None, child_count: 0, focusable: false, clickable: false,
    };
    let dup_action_id = dup_index.semantics_for_node(NodeId(20)).custom_actions[0].android_id;
    assert!(dup_index.semantics_for_query(Some(50), FOCUS_NONE, &dup_query).is_empty());
    assert!(dup_index.resolve_custom_action(50, dup_action_id).is_none());
    dup_index.bind_virtual_view(50, NodeId(20));
    assert_eq!(dup_index.resolve_custom_action(50, dup_action_id).map(|r| r.target_node), Some(NodeId(20)));
}

#[test]
fn rune_view_kotlin_bridge_populates_actions_collections_and_api28_gated_pane_titles() {
    assert!(RUNE_VIEW_KT.contains("private external fun nativeA11yNodeSemantics("));
    assert!(RUNE_VIEW_KT.contains("AccessibilityNodeInfo.AccessibilityAction(actionId, label)"));
    assert!(RUNE_VIEW_KT.contains("AccessibilityNodeInfo.CollectionInfo.obtain("));
    assert!(RUNE_VIEW_KT.contains("AccessibilityNodeInfo.CollectionItemInfo.obtain("));
    assert!(RUNE_VIEW_KT.contains("if (Build.VERSION.SDK_INT >= 28)"));
    assert!(RUNE_VIEW_KT.contains("info.paneTitle = paneTitle"));
    assert!(RUNE_VIEW_KT.contains("fun sendA11yPaneEvent("));
    assert!(RUNE_VIEW_KT.contains("Build.VERSION.SDK_INT < 28"));
    assert!(RUNE_VIEW_KT.contains("AccessibilityEvent.TYPE_WINDOW_STATE_CHANGED"));
}

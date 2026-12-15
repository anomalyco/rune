use std::sync::Arc;

use rune_a11y::{Action, Affine, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate};

use crate::a11y::ios::{IosAdapter, IosFrame, IosTraits, IosTreeState};
use crate::a11y::tree::ROOT;
use crate::{Cx, El, Env, GrowthSpec, LiveRegion, Runtime, ScrollSpec, Waker, col, el, row, text};

fn noop_waker() -> Waker {
    Arc::new(|| {})
}

fn settle(rt: &mut Runtime<()>) {
    rt.frame(0.0);
    for _ in 0..32 {
        if !rt.frame(1.0 / 60.0) {
            break;
        }
    }
}

fn virtual_list_view(_: &(), _cx: &mut Cx<()>) -> El {
    col()
        .key("scroller")
        .size(400.0, 874.0)
        .scroll(ScrollSpec::default())
        .child(
            col()
                .key("list")
                .role("list")
                .w_full()
                .growth(GrowthSpec::default())
                .virtual_rows(
                    500,
                    64.0,
                    |_: &(), i| format!("row-{i}").into(),
                    |_: &(), i| {
                        row()
                            .w_full()
                            .h(64.0)
                            .role("listitem")
                            .label(format!("Row {i}"))
                            .a11y_action("pin", "Pin", |_: &mut (), _| {})
                            .child(
                                el().key(format!("btn-{i}"))
                                    .role("button")
                                    .label(format!("Open {i}"))
                                    .size(80.0, 64.0)
                                    .focusable(true)
                                    .on_press(|_: &mut ()| {}),
                            )
                    },
                ),
        )
}

#[test]
fn transform_container_list_items_and_groups_track_row_frames_and_clip_offscreen() {
    let mut rt = Runtime::new((), virtual_list_view, (400.0, 874.0), Env::new(true, 3.0));
    settle(&mut rt);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "List");

    let items: Vec<_> = adapter
        .elements()
        .iter()
        .filter(|e| e.role == Role::ListItem)
        .collect();
    assert_eq!(items.len(), 14, "only rows 0..=13 intersect the 874 pt viewport");
    for (i, item) in items.iter().enumerate() {
        let expected_label = format!("Row {i}");
        let expected_y = (i as f64) * 64.0;
        let expected_h = (874.0 - expected_y).min(64.0);
        assert_eq!(item.label.as_deref(), Some(expected_label.as_str()));
        assert_eq!(item.frame.x, 0.0);
        assert_eq!(item.frame.y, expected_y);
        assert_eq!(item.frame.height, expected_h);
        assert!(item.frame.width > 0.0 && item.frame.width <= 400.0);
        assert_eq!(item.custom_actions.len(), 1);
        assert_eq!(item.custom_actions[0].name, "Pin");
    }

    let buttons: Vec<_> = adapter
        .elements()
        .iter()
        .filter(|e| e.role == Role::Button)
        .collect();
    assert_eq!(buttons.len(), 14);
    for (i, btn) in buttons.iter().enumerate() {
        let expected_y = (i as f64) * 64.0;
        let expected_h = (874.0 - expected_y).min(64.0);
        assert_eq!(btn.frame, IosFrame::new(0.0, expected_y, 80.0, expected_h));
    }

    // Offset TabList and Region transform containers must also keep their window-space frames.
    fn offset_containers_view(_: &(), _cx: &mut Cx<()>) -> El {
        col()
            .size(400.0, 400.0)
            .pl(24.0)
            .pt(120.0)
            .gap(16.0)
            .child(
                row()
                    .key("tabs")
                    .role("tablist")
                    .label("Sections")
                    .size(300.0, 44.0)
                    .child(el().size(12.0, 12.0).a11y_hidden()),
            )
            .child(
                col()
                    .key("region")
                    .role("region")
                    .label("Summary")
                    .size(300.0, 80.0)
                    .child(el().size(12.0, 12.0).a11y_hidden()),
            )
    }

    let mut rt2 = Runtime::new((), offset_containers_view, (400.0, 400.0), Env::new(true, 3.0));
    settle(&mut rt2);
    let mut adapter2 = IosAdapter::new(noop_waker());
    let _ = adapter2.sync_immediate(rt2.core_mut(), "Containers");

    let tabs = adapter2
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("tabs"))
        .expect("tablist element present");
    assert_eq!(tabs.role, Role::TabList);
    assert_eq!(tabs.frame, IosFrame::new(24.0, 120.0, 300.0, 44.0));

    let region = adapter2
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("region"))
        .expect("region element present");
    assert_eq!(region.role, Role::Region);
    assert_eq!(region.frame, IosFrame::new(24.0, 180.0, 300.0, 80.0));
}

#[test]
fn scrolled_virtual_list_keeps_visible_rows_and_clamps_offscreen_focus_to_viewport() {
    let mut rt = Runtime::new((), virtual_list_view, (400.0, 874.0), Env::new(true, 3.0));
    settle(&mut rt);

    // Focus row 60's button while on-screen, then scroll to y = 4000 so it sits off-screen in
    // overscan while rows 62..=76 occupy the 0..874 logical-point viewport.
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 3840.0));
    settle(&mut rt);
    rt.update(|_, tx| tx.focus("btn-60", true));
    settle(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 4000.0));
    settle(&mut rt);
    assert_eq!(rt.scroll_offset_f64("scroller"), Some((0.0, 4000.0)));

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "ScrolledList");

    let items: Vec<_> = adapter
        .elements()
        .iter()
        .filter(|e| e.role == Role::ListItem)
        .collect();
    let expected_labels: Vec<String> = (62..=76).map(|i| format!("Row {i}")).collect();
    let actual_labels: Vec<String> = items.iter().filter_map(|e| e.label.clone()).collect();
    assert_eq!(actual_labels, expected_labels);

    for (idx, item) in items.iter().enumerate() {
        let row_num = 62 + idx;
        let raw_y0 = (row_num as f64) * 64.0 - 4000.0;
        let raw_y1 = raw_y0 + 64.0;
        let clipped_y0 = raw_y0.max(0.0);
        let clipped_y1 = raw_y1.min(874.0);
        assert_eq!(item.frame.y, clipped_y0);
        assert_eq!(item.frame.height, clipped_y1 - clipped_y0);
        assert!(item.frame.y >= 0.0 && item.frame.y + item.frame.height <= 874.0);
    }

    let focused = adapter
        .elements()
        .iter()
        .find(|e| e.identifier.as_deref() == Some("btn-60"))
        .expect("focused off-screen button stays reachable");
    assert!(focused.focused);
    assert_eq!(focused.frame, IosFrame::new(0.0, 0.0, 400.0, 874.0));
}

#[test]
fn toast_shaped_status_with_keyed_group_wrappers_emits_status_and_action_buttons() {
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        let content = col()
            .key("content")
            .a11y_hidden()
            .child(text("Message sent").key("title"))
            .child(text("Archived 2").key("description"));
        let close = row()
            .key("close")
            .role("button")
            .label("Close")
            .size(20.0, 20.0)
            .focusable(true)
            .on_press(|_: &mut ()| {});
        let top = row()
            .key("top")
            .w_full()
            .gap(12.0)
            .child(content)
            .child(close);
        let undo = el()
            .key("undo")
            .role("button")
            .label("Undo")
            .size(64.0, 28.0)
            .focusable(true)
            .on_press(|_: &mut ()| {});
        let actions = row().key("actions").gap(8.0).child(undo);

        col().size(400.0, 200.0).child(
            col()
                .key("toast-1")
                .role("status")
                .live_region(LiveRegion::Polite)
                .label("Message sent")
                .description("Archived 2")
                .w(320.0)
                .gap(8.0)
                .child(top)
                .child(actions),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 3.0));
    settle(&mut rt);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Toast");

    let summary: Vec<(Role, Option<&str>, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref(), e.hint.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Role::Status, Some("Message sent"), Some("Archived 2")),
            (Role::Button, Some("Close"), None),
            (Role::Button, Some("Undo"), None),
        ]
    );
    assert!(adapter.elements()[0].traits.contains(IosTraits::STATIC_TEXT));

    // Also verify `walk_interactive_only` intersects clip bounds through clipped Group wrappers.
    let status_id = NodeId(10);
    let group_id = NodeId(11);
    let vis_btn_id = NodeId(12);
    let part_btn_id = NodeId(13);
    let off_btn_id = NodeId(14);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 300.0, 200.0));
    root.set_children(vec![status_id]);

    let mut status = Node::new(Role::Status);
    status.set_label("Notice");
    status.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));
    status.set_children(vec![group_id]);

    let mut group = Node::new(Role::Group);
    group.set_transform(Affine::translate((0.0, -50.0)));
    group.set_bounds(Rect::new(0.0, 70.0, 300.0, 130.0));
    group.set_clips_children();
    group.set_children(vec![vis_btn_id, part_btn_id, off_btn_id]);

    let mk_btn = |lbl: &str, y0: f64, y1: f64| {
        let mut n = Node::new(Role::Button);
        n.set_label(lbl);
        n.set_bounds(Rect::new(10.0, y0, 110.0, y1));
        n.add_action(Action::Click);
        n
    };

    let mut tree = IosTreeState::default();
    let _ = tree.apply_update(&TreeUpdate {
        nodes: vec![
            (ROOT, root),
            (status_id, status),
            (group_id, group),
            (vis_btn_id, mk_btn("Keep", 80.0, 120.0)),
            (part_btn_id, mk_btn("Clip", 110.0, 150.0)),
            (off_btn_id, mk_btn("Hidden", 140.0, 180.0)),
        ],
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus: ROOT,
        kind: rune_a11y::UpdateKind::Full,
    });
    let clip_summary: Vec<(Role, Option<&str>, IosFrame)> = tree
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref(), e.frame))
        .collect();
    assert_eq!(
        clip_summary,
        vec![
            (Role::Status, Some("Notice"), IosFrame::new(0.0, 0.0, 300.0, 100.0)),
            (Role::Button, Some("Keep"), IosFrame::new(10.0, 30.0, 100.0, 40.0)),
            (Role::Button, Some("Clip"), IosFrame::new(10.0, 60.0, 100.0, 20.0)),
        ]
    );
}

#[test]
fn callout_shaped_note_with_visible_prose_inside_keyed_group_does_not_double_read() {
    fn view(_: &(), _cx: &mut Cx<()>) -> El {
        let body = col()
            .key("body")
            .gap(4.0)
            .child(text("Unsaved changes").key("title"))
            .child(text("Save before closing.").key("description"))
            .child(
                row().key("actions").gap(8.0).child(
                    el().key("save")
                        .role("button")
                        .label("Save")
                        .size(64.0, 28.0)
                        .focusable(true)
                        .on_press(|_: &mut ()| {}),
                ),
            );
        let close = row()
            .key("close")
            .role("button")
            .label("Close")
            .size(20.0, 20.0)
            .focusable(true)
            .on_press(|_: &mut ()| {});

        col().size(400.0, 200.0).child(
            row()
                .key("callout-1")
                .role("note")
                .label("Unsaved changes")
                .w(360.0)
                .gap(8.0)
                .child(body)
                .child(close),
        )
    }

    let mut rt = Runtime::new((), view, (400.0, 200.0), Env::new(true, 3.0));
    settle(&mut rt);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "Callout");

    let summary: Vec<(Role, Option<&str>)> = adapter
        .elements()
        .iter()
        .map(|e| (e.role, e.label.as_deref()))
        .collect();
    assert_eq!(
        summary,
        vec![
            (Role::Label, Some("Unsaved changes")),
            (Role::Label, Some("Save before closing.")),
            (Role::Button, Some("Save")),
            (Role::Button, Some("Close")),
        ]
    );
}

#[test]
fn nested_disjoint_clipping_containers_omit_unfocused_and_never_leak_raw_frame() {
    let outer_id = NodeId(20);
    let inner_id = NodeId(21);
    let hidden_btn_id = NodeId(22);
    let focused_btn_id = NodeId(23);
    let status_id = NodeId(24);
    let disjoint_group_id = NodeId(25);
    let group_btn_id = NodeId(26);

    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 300.0, 400.0));
    root.set_children(vec![outer_id, status_id]);

    let mut outer = Node::new(Role::ScrollView);
    outer.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));
    outer.set_clips_children();
    outer.set_children(vec![inner_id]);

    let mut inner = Node::new(Role::ScrollView);
    inner.set_bounds(Rect::new(0.0, 200.0, 300.0, 300.0));
    inner.set_clips_children();
    inner.set_children(vec![hidden_btn_id, focused_btn_id]);

    let mk_btn = |lbl: &str, y0: f64, y1: f64| {
        let mut n = Node::new(Role::Button);
        n.set_label(lbl);
        n.set_bounds(Rect::new(10.0, y0, 110.0, y1));
        n.add_action(Action::Click);
        n.add_action(Action::Focus);
        n
    };

    let mut status = Node::new(Role::Status);
    status.set_label("Banner");
    status.set_bounds(Rect::new(0.0, 0.0, 300.0, 100.0));
    status.set_clips_children();
    status.set_children(vec![disjoint_group_id]);

    let mut disjoint_group = Node::new(Role::Group);
    disjoint_group.set_bounds(Rect::new(0.0, 200.0, 300.0, 300.0));
    disjoint_group.set_clips_children();
    disjoint_group.set_children(vec![group_btn_id]);

    let mut tree = IosTreeState::default();
    let _ = tree.apply_update(&TreeUpdate {
        nodes: vec![
            (ROOT, root),
            (outer_id, outer),
            (inner_id, inner),
            (hidden_btn_id, mk_btn("Hidden", 210.0, 250.0)),
            (focused_btn_id, mk_btn("Focused", 250.0, 290.0)),
            (status_id, status),
            (disjoint_group_id, disjoint_group),
            (group_btn_id, mk_btn("Unreachable", 210.0, 250.0)),
        ],
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus: focused_btn_id,
        kind: rune_a11y::UpdateKind::Full,
    });

    let ids: Vec<NodeId> = tree.elements().iter().map(|e| e.node_id).collect();
    assert_eq!(ids, vec![focused_btn_id, status_id]);

    let focused_el = tree.element_by_node(focused_btn_id).expect("focused stays reachable");
    assert!(focused_el.focused);
    assert!(
        focused_el.frame.is_empty(),
        "focused control inside disjoint clips must not leak raw unclipped frame: {:?}",
        focused_el.frame
    );

    let status_el = tree.element_by_node(status_id).expect("status present");
    assert_eq!(status_el.frame, IosFrame::new(0.0, 0.0, 300.0, 100.0));
}

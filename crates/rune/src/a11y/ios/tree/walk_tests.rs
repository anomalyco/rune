use std::sync::Arc;

use rune_a11y::{
    A11yTree, Action, Affine, Node, NodeId, Rect, Role, SharedA11yTree, TreeId, TreeInfo,
    TreeUpdate,
};

use crate::a11y::ios::{IosAdapter, IosFrame, IosNotification, IosTraits, IosTreeState};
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

#[test]
fn cx_zoom_scales_ios_frames_and_scroll_clips_without_leaking_window_scale() {
    fn view(zoom: &f32, cx: &mut Cx<f32>) -> El {
        cx.zoom(*zoom);
        let list = col()
            .w(120.0)
            .child(el().size(120.0, 40.0))
            .child(
                el().key("row-mid")
                    .role("button")
                    .label("Mid")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut f32| {}),
            )
            .child(
                el().key("row-bottom")
                    .role("button")
                    .label("Bottom")
                    .size(80.0, 40.0)
                    .focusable(true)
                    .on_press(|_: &mut f32| {}),
            )
            .child(el().size(120.0, 80.0));
        col()
            .w_full()
            .h_full()
            .pl(24.0)
            .pt(32.0)
            .child(
                el().key("btn")
                    .role("button")
                    .label("Save")
                    .size(80.0, 24.0)
                    .focusable(true)
                    .on_press(|_: &mut f32| {}),
            )
            .child(
                col()
                    .key("scroller")
                    .size(120.0, 60.0)
                    .scroll(ScrollSpec::default())
                    .child(list),
            )
    }

    let settle_zoom = |rt: &mut Runtime<f32>| {
        rt.frame(0.0);
        for _ in 0..32 {
            if !rt.frame(1.0 / 60.0) {
                break;
            }
        }
    };
    let frame_of = |adapter: &IosAdapter, key: &str| {
        adapter
            .elements()
            .iter()
            .find(|e| e.identifier.as_deref() == Some(key))
            .unwrap_or_else(|| panic!("missing element {key:?}"))
            .frame
    };

    let mut rt = Runtime::new(1.0_f32, view, (400.0, 600.0), Env::new(true, 2.0));
    settle_zoom(&mut rt);
    rt.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 50.0));
    settle_zoom(&mut rt);
    assert_eq!(rt.zoom(), 1.0);
    assert_eq!(rt.scroll_offset_f64("scroller"), Some((0.0, 50.0)));

    // Scroller clip in view points is (24, 56, 120, 60) -> y in [56, 116].
    // With scroll_y = 50:
    //   row-mid:    y = [56 + 40 - 50, 56 + 80 - 50]  = [46, 86]  -> clipped [56, 86]  (h = 30)
    //   row-bottom: y = [56 + 80 - 50, 56 + 120 - 50] = [86, 126] -> clipped [86, 116] (h = 30)
    let mut adapter = IosAdapter::new(noop_waker());
    let init = adapter.sync_immediate(rt.core_mut(), "Zoom");
    assert!(init.changed);
    assert_eq!(frame_of(&adapter, "btn"), IosFrame::new(24.0, 32.0, 80.0, 24.0));
    assert_eq!(frame_of(&adapter, "row-mid"), IosFrame::new(24.0, 56.0, 80.0, 30.0));
    assert_eq!(frame_of(&adapter, "row-bottom"), IosFrame::new(24.0, 86.0, 80.0, 30.0));

    // Raising Cx::zoom to 1.5 with window_scale = 2.0 scales UIKit point frames by 1.5 (not 3.0).
    rt.update(|z, _| *z = 1.5);
    settle_zoom(&mut rt);
    assert_eq!(rt.zoom(), 1.5);
    assert_eq!(rt.scroll_offset_f64("scroller"), Some((0.0, 50.0)));

    let zoomed = adapter.sync_on_frame(rt.core_mut(), crate::time::now());
    assert!(zoomed.changed);
    assert!(zoomed
        .notifications
        .iter()
        .any(|n| matches!(n, IosNotification::LayoutChanged { .. })));
    assert_eq!(frame_of(&adapter, "btn"), IosFrame::new(36.0, 48.0, 120.0, 36.0));
    assert_eq!(frame_of(&adapter, "row-mid"), IosFrame::new(36.0, 84.0, 120.0, 45.0));
    assert_eq!(frame_of(&adapter, "row-bottom"), IosFrame::new(36.0, 129.0, 120.0, 45.0));

    // A fresh adapter activating via sync_immediate at zoom = 1.5 gets the same scaled frames.
    let mut rt_zoomed = Runtime::new(1.5_f32, view, (400.0, 600.0), Env::new(true, 2.0));
    settle_zoom(&mut rt_zoomed);
    rt_zoomed.update(|_, tx| tx.scroll_to_instant("scroller", 0.0, 50.0));
    settle_zoom(&mut rt_zoomed);
    assert_eq!(rt_zoomed.zoom(), 1.5);
    assert_eq!(rt_zoomed.scroll_offset_f64("scroller"), Some((0.0, 50.0)));

    let mut fresh = IosAdapter::new(noop_waker());
    let fresh_init = fresh.sync_immediate(rt_zoomed.core_mut(), "Zoom");
    assert!(fresh_init.changed);
    assert_eq!(frame_of(&fresh, "btn"), IosFrame::new(36.0, 48.0, 120.0, 36.0));
    assert_eq!(frame_of(&fresh, "row-mid"), IosFrame::new(36.0, 84.0, 120.0, 45.0));
    assert_eq!(frame_of(&fresh, "row-bottom"), IosFrame::new(36.0, 129.0, 120.0, 45.0));
}

#[test]
fn non_positive_or_non_finite_zoom_falls_back_to_unit_scale() {
    let btn_id = NodeId(42);
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 300.0, 400.0));
    root.set_transform(Affine::scale(2.0));
    root.set_children(vec![btn_id]);

    let mut btn = Node::new(Role::Button);
    btn.set_label("Go");
    btn.set_bounds(Rect::new(10.0, 20.0, 90.0, 60.0));
    btn.add_action(Action::Click);
    btn.add_action(Action::Focus);

    let update = TreeUpdate {
        nodes: vec![(ROOT, root), (btn_id, btn)],
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus: ROOT,
        kind: rune_a11y::UpdateKind::Full,
    };
    let shared = SharedA11yTree::new(A11yTree::new(update.clone(), true));

    let mut tree = IosTreeState::default();
    assert_eq!(tree.resync_zoom(1.5), None);

    let init = tree.sync_shared(shared.clone(), 1.0);
    assert!(init.changed);
    assert_eq!(
        tree.element_by_node(btn_id).expect("button present").frame,
        IosFrame::new(10.0, 20.0, 80.0, 40.0)
    );
    assert_eq!(tree.resync_zoom(1.0), None);

    let up = tree.resync_zoom(1.5).expect("zoom 1.0 -> 1.5 resyncs");
    assert!(up.changed);
    assert!(up
        .notifications
        .iter()
        .any(|n| matches!(n, IosNotification::LayoutChanged { focus: None })));
    assert_eq!(
        tree.element_by_node(btn_id).expect("button present").frame,
        IosFrame::new(15.0, 30.0, 120.0, 60.0)
    );
    assert_eq!(tree.resync_zoom(1.5), None);

    for bad in [0.0, -0.0, -1.5, f32::NAN, f32::INFINITY, f32::NEG_INFINITY] {
        let _ = tree.sync_shared(shared.clone(), bad);
        assert_eq!(
            tree.element_by_node(btn_id).expect("button present").frame,
            IosFrame::new(10.0, 20.0, 80.0, 40.0),
            "sync_shared with invalid zoom {bad:?} must fall back to 1.0 without root scale"
        );
        assert!(tree.resync_zoom(1.5).is_some());
        let reset = tree
            .resync_zoom(bad)
            .expect("resync_zoom from 1.5 to invalid zoom resets to 1.0");
        assert!(reset.changed);
        assert_eq!(
            tree.element_by_node(btn_id).expect("button present").frame,
            IosFrame::new(10.0, 20.0, 80.0, 40.0),
            "resync_zoom with invalid zoom {bad:?} must fall back to 1.0 without root scale"
        );
        assert_eq!(tree.resync_zoom(1.0), None);
    }

    assert!(tree.resync_zoom(1.5).is_some());
    let _ = tree.apply_update(&update);
    assert_eq!(
        tree.element_by_node(btn_id).expect("button present").frame,
        IosFrame::new(10.0, 20.0, 80.0, 40.0)
    );
    assert_eq!(tree.resync_zoom(1.0), None);

    tree.clear();
    assert_eq!(tree.resync_zoom(1.5), None);
}

#[test]
fn named_scrollers_and_groups_become_nested_groups_over_their_elements() {
    fn view(_: &(), _: &mut Cx<()>) -> El {
        col()
            .size(320.0, 600.0)
            .child(
                col()
                    .key("feed")
                    .label("Feed")
                    .size(300.0, 400.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        el().key("like")
                            .role("button")
                            .label("Like")
                            .size(100.0, 40.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    )
                    .child(
                        col()
                            .key("actions")
                            .role("group")
                            .label("Actions")
                            .size(200.0, 40.0)
                            .child(
                                el().key("share")
                                    .role("button")
                                    .label("Share")
                                    .size(100.0, 40.0)
                                    .focusable(true)
                                    .on_press(|_: &mut ()| {}),
                            ),
                    )
                    .child(col().key("empty").role("group").label("Empty").size(200.0, 40.0)),
            )
            .child(
                col()
                    .key("plain")
                    .size(300.0, 100.0)
                    .scroll(ScrollSpec::default())
                    .child(
                        el().key("more")
                            .role("button")
                            .label("More")
                            .size(100.0, 40.0)
                            .focusable(true)
                            .on_press(|_: &mut ()| {}),
                    ),
            )
    }

    let mut rt = Runtime::new((), view, (320.0, 600.0), Env::new(true, 2.0));
    settle(&mut rt);

    let mut adapter = IosAdapter::new(noop_waker());
    let _ = adapter.sync_immediate(rt.core_mut(), "App");

    let labels: Vec<_> = adapter.elements().iter().map(|e| e.label.as_deref()).collect();
    assert_eq!(labels, [Some("Like"), Some("Share"), Some("Empty"), Some("More")]);

    let groups = adapter.groups();
    assert_eq!(groups.len(), 2, "expected Feed and Actions only: {groups:?}");
    assert_eq!(groups[0].label, "Feed");
    assert_eq!(groups[0].identifier.as_deref(), Some("feed"));
    assert_eq!(groups[0].range, 0..3);
    assert_eq!(groups[1].label, "Actions");
    assert_eq!(groups[1].identifier.as_deref(), Some("actions"));
    assert_eq!(groups[1].range, 1..2);
}

#[test]
fn equal_range_nested_groups_stay_outer_first_and_delta_updates_rebuild() {
    let (outer_id, inner_id, btn_id) = (NodeId(10), NodeId(11), NodeId(12));
    let mut root = Node::new(Role::Window);
    root.set_label("Window");
    root.set_children(vec![outer_id]);

    let mut outer = Node::new(Role::ScrollView);
    outer.set_label("Outer");
    outer.set_bounds(Rect::new(0.0, 10.0, 200.0, 110.0));
    outer.set_children(vec![inner_id]);

    let mut inner = Node::new(Role::GenericContainer);
    inner.set_label("Inner");
    inner.set_bounds(Rect::new(0.0, 20.0, 200.0, 80.0));
    inner.set_children(vec![btn_id]);

    let mut btn = Node::new(Role::Button);
    btn.set_label("Go");
    btn.set_bounds(Rect::new(10.0, 30.0, 90.0, 60.0));
    btn.add_action(Action::Click);

    let mut state = IosTreeState::default();
    let initial = TreeUpdate {
        nodes: vec![
            (ROOT, root),
            (outer_id, outer.clone()),
            (inner_id, inner),
            (btn_id, btn),
        ],
        tree: Some(TreeInfo::new(ROOT)),
        tree_id: TreeId::ROOT,
        focus: ROOT,
        kind: rune_a11y::UpdateKind::Full,
    };
    let _ = state.apply_update(&initial);
    let names: Vec<_> = state.groups().iter().map(|g| (g.label.as_str(), g.range.clone())).collect();
    assert_eq!(names, [("Outer", 0..1), ("Inner", 0..1)]);

    // Renaming a group node (reachable, non-element) triggers a full rebuild and reports changed.
    outer.set_label("Renamed");
    let delta = TreeUpdate {
        nodes: vec![(outer_id, outer)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: ROOT,
        kind: rune_a11y::UpdateKind::Incremental,
    };
    let outcome = state.apply_update(&delta);
    assert!(outcome.changed);
    assert_eq!(state.groups()[0].label, "Renamed");

    state.clear();
    assert!(state.groups().is_empty());
}

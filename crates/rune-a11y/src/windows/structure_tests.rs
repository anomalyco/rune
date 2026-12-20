//! Unit tests for Windows UIA `HeaderItem` control types, `UIA_LabeledByPropertyId`,
//! `UIA_IsOffscreenPropertyId`, and coalesced `UiaRaiseStructureChangedEvent` delivery.

#![allow(non_upper_case_globals)]

use core::ffi::c_void;
use std::ptr;
use std::sync::Arc;

use rune_core::com::{ComPtr, HResult, Variant as ComVariant};
use rune_win32::Win32::{
    System::Variant::{VT_BOOL, VT_EMPTY, VT_I4, VT_UNKNOWN},
    UI::Accessibility::*,
};

use crate::{
    A11yTree, ActionRequest, Node, NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::adapter::QueuedEvents;
use super::changes::AdapterChangeHandler;
use super::com::{IRawElementProviderSimple, test_client};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::node::{RUNTIME_ID_SIZE, runtime_id_from_node_id};
use super::util::QueuedEvent;

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>, focus: NodeId) -> Arc<Context> {
    let update = TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus,
        kind: UpdateKind::Full,
    };
    let tree = A11yTree::new(update, true);
    Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn apply_update(context: &Arc<Context>, nodes: Vec<(NodeId, Node)>) -> Vec<QueuedEvent> {
    let mut handler = AdapterChangeHandler::new(context);
    let mut tree = context.write_tree();
    let focus = tree.focus().map_or(NodeId(0), |n| n.id());
    tree.apply_update(
        TreeUpdate {
            nodes,
            tree: None,
            tree_id: TreeId::ROOT,
            focus,
            kind: UpdateKind::Incremental,
        },
        &mut handler,
    );
    handler.finish(&tree);
    handler.queue
}

fn simple(context: &Arc<Context>, id: NodeId) -> ComPtr<IRawElementProviderSimple> {
    context
        .get_or_create_platform_node(id)
        .unwrap()
        .into_simple()
}

fn get_prop(context: &Arc<Context>, id: NodeId, prop: UIA_PROPERTY_ID) -> ComVariant {
    let el = simple(context, id);
    // SAFETY: `el` is a live in-process `IRawElementProviderSimple`.
    unsafe { test_client::get_property_value(&el, prop) }.unwrap()
}

fn as_i32(v: &ComVariant) -> i32 {
    assert_eq!(v.vt(), VT_I4);
    // SAFETY: `vt()` was verified to be `VT_I4`.
    unsafe { v.as_raw().Anonymous.Anonymous.Anonymous.lVal }
}

fn as_bool(v: &ComVariant) -> bool {
    assert_eq!(v.vt(), VT_BOOL);
    // SAFETY: `vt()` was verified to be `VT_BOOL`.
    unsafe { v.as_raw().Anonymous.Anonymous.Anonymous.boolVal != 0 }
}

fn as_unknown_raw(v: &ComVariant) -> *mut c_void {
    assert_eq!(v.vt(), VT_UNKNOWN);
    // SAFETY: `vt()` was verified to be `VT_UNKNOWN`.
    unsafe { v.as_raw().Anonymous.Anonymous.Anonymous.punkVal }
}

type StructRec = (
    *mut c_void,
    StructureChangeType,
    Option<[i32; RUNTIME_ID_SIZE]>,
);

fn structure_events(events: &[QueuedEvent]) -> Vec<StructRec> {
    events
        .iter()
        .filter_map(|ev| match ev {
            QueuedEvent::StructureChanged {
                element,
                change_type,
                runtime_id,
            } => Some((element.as_raw(), *change_type, *runtime_id)),
            _ => None,
        })
        .collect()
}

#[test]
fn header_roles_map_to_header_item_while_rows_and_cells_stay_data_item() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), Node::new(Role::ColumnHeader)),
            (NodeId(2), Node::new(Role::RowHeader)),
            (NodeId(3), Node::new(Role::Row)),
            (NodeId(4), Node::new(Role::Cell)),
            (NodeId(5), Node::new(Role::GridCell)),
        ],
        NodeId(0),
    );
    assert_eq!(
        as_i32(&get_prop(&ctx, NodeId(1), UIA_ControlTypePropertyId)),
        UIA_HeaderItemControlTypeId
    );
    assert_eq!(
        as_i32(&get_prop(&ctx, NodeId(2), UIA_ControlTypePropertyId)),
        UIA_HeaderItemControlTypeId
    );
    for id in [NodeId(3), NodeId(4), NodeId(5)] {
        assert_eq!(
            as_i32(&get_prop(&ctx, id, UIA_ControlTypePropertyId)),
            UIA_DataItemControlTypeId
        );
    }
}

#[test]
fn labeled_by_returns_first_included_provider_and_emits_property_changes() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4)]);
    let mut hidden = Node::new(Role::Label);
    hidden.set_hidden();
    let mut lbl_a = Node::new(Role::Label);
    lbl_a.set_label("First");
    let mut lbl_b = Node::new(Role::Label);
    lbl_b.set_label("Second");
    let mut btn = Node::new(Role::Button);
    btn.set_labelled_by(vec![NodeId(1), NodeId(2), NodeId(3)]);

    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), hidden),
            (NodeId(2), lbl_a),
            (NodeId(3), lbl_b),
            (NodeId(4), btn),
        ],
        NodeId(0),
    );
    assert_eq!(
        get_prop(&ctx, NodeId(2), UIA_LabeledByPropertyId).vt(),
        VT_EMPTY
    );
    let el_a = simple(&ctx, NodeId(2));
    let el_b = simple(&ctx, NodeId(3));
    let (raw_a, raw_b) = (el_a.as_raw(), el_b.as_raw());
    assert_eq!(
        as_unknown_raw(&get_prop(&ctx, NodeId(4), UIA_LabeledByPropertyId)),
        raw_a
    );

    // Switching label emits UIA_LabeledByPropertyId pointing at lbl_b.
    let mut btn_b = Node::new(Role::Button);
    btn_b.set_labelled_by(vec![NodeId(3)]);
    let evs = apply_update(&ctx, vec![(NodeId(4), btn_b)]);
    let new_v = evs
        .iter()
        .find_map(|e| match e {
            QueuedEvent::PropertyChanged {
                property_id,
                new_value,
                ..
            } if *property_id == UIA_LabeledByPropertyId => Some(new_value),
            _ => None,
        })
        .expect("expected UIA_LabeledByPropertyId change");
    assert_eq!(as_unknown_raw(new_v), raw_b);

    // Clearing label emits VT_EMPTY and GetPropertyValue returns VT_EMPTY.
    let evs_clear = apply_update(&ctx, vec![(NodeId(4), Node::new(Role::Button))]);
    let cleared = evs_clear
        .iter()
        .find_map(|e| match e {
            QueuedEvent::PropertyChanged {
                property_id,
                new_value,
                ..
            } if *property_id == UIA_LabeledByPropertyId => Some(new_value),
            _ => None,
        })
        .expect("expected UIA_LabeledByPropertyId clear");
    assert_eq!(cleared.vt(), VT_EMPTY);
    assert_eq!(
        get_prop(&ctx, NodeId(4), UIA_LabeledByPropertyId).vt(),
        VT_EMPTY
    );
}

#[test]
fn is_offscreen_tracks_hidden_empty_clipped_and_bounds_transitions() {
    let mut root = Node::new(Role::Window);
    root.set_bounds(Rect::new(0.0, 0.0, 400.0, 300.0));
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);

    let unbounded = Node::new(Role::Button);
    let mut empty = Node::new(Role::Button);
    empty.set_bounds(Rect::new(0.0, 0.0, 0.0, 10.0));
    let mut hidden_focused = Node::new(Role::Button);
    hidden_focused.set_hidden();
    hidden_focused.set_bounds(Rect::new(10.0, 10.0, 50.0, 30.0));
    let mut outside_root = Node::new(Role::Button);
    outside_root.set_bounds(Rect::new(0.0, 500.0, 100.0, 520.0));

    let mut scroll = Node::new(Role::ScrollView);
    scroll.set_clips_children();
    scroll.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    scroll.set_children(vec![NodeId(6), NodeId(7)]);
    let mut row_in = Node::new(Role::ListItem);
    row_in.set_bounds(Rect::new(0.0, 20.0, 200.0, 40.0));
    let mut row_buf = Node::new(Role::ListItem);
    row_buf.set_bounds(Rect::new(0.0, 110.0, 200.0, 130.0));

    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), unbounded),
            (NodeId(2), empty),
            (NodeId(3), hidden_focused),
            (NodeId(4), outside_root),
            (NodeId(5), scroll),
            (NodeId(6), row_in),
            (NodeId(7), row_buf),
        ],
        NodeId(3),
    );
    assert!(!as_bool(&get_prop(
        &ctx,
        NodeId(1),
        UIA_IsOffscreenPropertyId
    )));
    assert!(as_bool(&get_prop(
        &ctx,
        NodeId(2),
        UIA_IsOffscreenPropertyId
    )));
    assert!(as_bool(&get_prop(
        &ctx,
        NodeId(3),
        UIA_IsOffscreenPropertyId
    )));
    assert!(as_bool(&get_prop(
        &ctx,
        NodeId(4),
        UIA_IsOffscreenPropertyId
    )));
    assert!(!as_bool(&get_prop(
        &ctx,
        NodeId(6),
        UIA_IsOffscreenPropertyId
    )));
    assert!(as_bool(&get_prop(
        &ctx,
        NodeId(7),
        UIA_IsOffscreenPropertyId
    )));

    // Moving the 1-item buffer row into view must emit UIA_IsOffscreenPropertyId (true -> false).
    let mut row_visible = Node::new(Role::ListItem);
    row_visible.set_bounds(Rect::new(0.0, 80.0, 200.0, 100.0));
    let evs = apply_update(&ctx, vec![(NodeId(7), row_visible)]);
    let (old_v, new_v) = evs
        .iter()
        .find_map(|e| match e {
            QueuedEvent::PropertyChanged {
                property_id,
                old_value,
                new_value,
                ..
            } if *property_id == UIA_IsOffscreenPropertyId => {
                Some((as_bool(old_value), as_bool(new_value)))
            }
            _ => None,
        })
        .expect("expected UIA_IsOffscreenPropertyId transition");
    assert_eq!((old_v, new_v), (true, false));
}

#[test]
fn structure_changed_emits_add_remove_and_coalesces_bulk_updates() {
    let ctx = make_context(vec![(NodeId(0), Node::new(Role::Window))], NodeId(0));
    let root_el = simple(&ctx, NodeId(0));
    let root_raw = root_el.as_raw();
    let rt = |id| runtime_id_from_node_id(TreeId::ROOT, NodeId(id));

    // Single child added -> ChildAdded on the added child.
    let mut r1 = Node::new(Role::Window);
    r1.set_children(vec![NodeId(1), NodeId(99)]);
    let mut tr = Node::new(Role::TextRun);
    tr.set_value("ignored");
    let ev1 = apply_update(
        &ctx,
        vec![
            (NodeId(0), r1),
            (NodeId(1), Node::new(Role::Button)),
            (NodeId(99), tr),
        ],
    );
    let el1 = simple(&ctx, NodeId(1));
    assert_eq!(
        structure_events(&ev1),
        vec![(el1.as_raw(), StructureChangeType_ChildAdded, Some(rt(1)))]
    );

    // Single child removed -> ChildRemoved on surviving parent with removed child's runtime ID.
    let ev2 = apply_update(&ctx, vec![(NodeId(0), Node::new(Role::Window))]);
    assert_eq!(
        structure_events(&ev2),
        vec![(root_raw, StructureChangeType_ChildRemoved, Some(rt(1)))]
    );

    // Bulk add (3 children) -> single ChildrenInvalidated on parent.
    let mut r3 = Node::new(Role::Window);
    r3.set_children(vec![NodeId(2), NodeId(3), NodeId(4)]);
    let ev3 = apply_update(
        &ctx,
        vec![
            (NodeId(0), r3),
            (NodeId(2), Node::new(Role::Button)),
            (NodeId(3), Node::new(Role::Button)),
            (NodeId(4), Node::new(Role::Button)),
        ],
    );
    assert_eq!(
        structure_events(&ev3),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );

    // Mixed remove + add -> single ChildrenInvalidated on parent.
    let mut r4 = Node::new(Role::Window);
    r4.set_children(vec![NodeId(3), NodeId(4), NodeId(5)]);
    let ev4 = apply_update(
        &ctx,
        vec![(NodeId(0), r4), (NodeId(5), Node::new(Role::Button))],
    );
    assert_eq!(
        structure_events(&ev4),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );

    // Reorder with identical set -> single ChildrenInvalidated on parent.
    let mut r5 = Node::new(Role::Window);
    r5.set_children(vec![NodeId(5), NodeId(4), NodeId(3)]);
    let ev5 = apply_update(&ctx, vec![(NodeId(0), r5)]);
    assert_eq!(
        structure_events(&ev5),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );

    // Simultaneous reorder + single addition must emit ChildrenInvalidated, not just ChildAdded.
    let mut r6 = Node::new(Role::Window);
    r6.set_children(vec![NodeId(4), NodeId(5), NodeId(3), NodeId(6)]);
    let ev6 = apply_update(
        &ctx,
        vec![(NodeId(0), r6), (NodeId(6), Node::new(Role::Button))],
    );
    assert_eq!(
        structure_events(&ev6),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );

    // Simultaneous reorder + single removal must emit ChildrenInvalidated, not just ChildRemoved.
    let mut r7 = Node::new(Role::Window);
    r7.set_children(vec![NodeId(6), NodeId(4), NodeId(3)]);
    let ev7 = apply_update(&ctx, vec![(NodeId(0), r7)]);
    assert_eq!(
        structure_events(&ev7),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );
}

#[test]
fn structure_changed_tracks_reorders_and_visibility_inside_excluded_container() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut gc = Node::new(Role::GenericContainer);
    gc.set_children(vec![NodeId(2), NodeId(3)]);
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(1), gc),
            (NodeId(2), Node::new(Role::Button)),
            (NodeId(3), Node::new(Role::Button)),
        ],
        NodeId(0),
    );
    let root_el = simple(&ctx, NodeId(0));
    let root_raw = root_el.as_raw();

    // Reordering children inside an excluded GenericContainer notifies the visible parent.
    let mut gc_swap = Node::new(Role::GenericContainer);
    gc_swap.set_children(vec![NodeId(3), NodeId(2)]);
    let ev_swap = apply_update(&ctx, vec![(NodeId(1), gc_swap)]);
    assert_eq!(
        structure_events(&ev_swap),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );

    // Pure single append inside GenericContainer stays ChildAdded on the added child.
    let mut gc_add = Node::new(Role::GenericContainer);
    gc_add.set_children(vec![NodeId(3), NodeId(2), NodeId(4)]);
    let ev_add = apply_update(
        &ctx,
        vec![(NodeId(1), gc_add), (NodeId(4), Node::new(Role::Button))],
    );
    let el4 = simple(&ctx, NodeId(4));
    assert_eq!(
        structure_events(&ev_add),
        vec![(
            el4.as_raw(),
            StructureChangeType_ChildAdded,
            Some(runtime_id_from_node_id(TreeId::ROOT, NodeId(4)))
        )]
    );

    // Simultaneous reorder + single addition inside GenericContainer emits ChildrenInvalidated.
    let mut gc_both = Node::new(Role::GenericContainer);
    gc_both.set_children(vec![NodeId(2), NodeId(3), NodeId(4), NodeId(5)]);
    let ev_both = apply_update(
        &ctx,
        vec![(NodeId(1), gc_both), (NodeId(5), Node::new(Role::Button))],
    );
    assert_eq!(
        structure_events(&ev_both),
        vec![(root_raw, StructureChangeType_ChildrenInvalidated, None)]
    );
}

#[test]
fn structure_changed_handles_nested_subtrees_visibility_reparent_and_raise_with() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(20), NodeId(21)]);
    let mut p_a = Node::new(Role::Region);
    p_a.set_children(vec![NodeId(22)]);
    let ctx = make_context(
        vec![
            (NodeId(0), root),
            (NodeId(20), p_a),
            (NodeId(21), Node::new(Role::Region)),
            (NodeId(22), Node::new(Role::Button)),
        ],
        NodeId(0),
    );
    let root_el = simple(&ctx, NodeId(0));
    let pa_el = simple(&ctx, NodeId(20));
    let btn_el = simple(&ctx, NodeId(22));
    let (root_raw, pa_raw, btn_raw) = (root_el.as_raw(), pa_el.as_raw(), btn_el.as_raw());
    let rt = |id| runtime_id_from_node_id(TreeId::ROOT, NodeId(id));

    // Reparent Button(22) from Region(20) to Region(21).
    let mut pb_with = Node::new(Role::Region);
    pb_with.set_children(vec![NodeId(22)]);
    let ev_rep = apply_update(
        &ctx,
        vec![(NodeId(20), Node::new(Role::Region)), (NodeId(21), pb_with)],
    );
    assert_eq!(
        structure_events(&ev_rep),
        vec![
            (pa_raw, StructureChangeType_ChildRemoved, Some(rt(22))),
            (btn_raw, StructureChangeType_ChildAdded, Some(rt(22))),
        ]
    );

    // Hide then show Region(20).
    let mut pa_hidden = Node::new(Role::Region);
    pa_hidden.set_hidden();
    let ev_hide = apply_update(&ctx, vec![(NodeId(20), pa_hidden)]);
    assert_eq!(
        structure_events(&ev_hide),
        vec![(root_raw, StructureChangeType_ChildRemoved, Some(rt(20)))]
    );
    let ev_show = apply_update(&ctx, vec![(NodeId(20), Node::new(Role::Region))]);
    assert_eq!(
        structure_events(&ev_show),
        vec![(pa_raw, StructureChangeType_ChildAdded, Some(rt(20)))]
    );

    // Newly mounted Dialog(10) with nested children emits only ChildAdded(10) (no nested churn).
    let mut r_dlg = Node::new(Role::Window);
    r_dlg.set_children(vec![NodeId(20), NodeId(21), NodeId(10)]);
    let mut dlg = Node::new(Role::Dialog);
    dlg.set_children(vec![NodeId(11), NodeId(12)]);
    let ev_dlg = apply_update(
        &ctx,
        vec![
            (NodeId(0), r_dlg),
            (NodeId(10), dlg),
            (NodeId(11), Node::new(Role::Button)),
            (NodeId(12), Node::new(Role::Button)),
        ],
    );
    let dlg_el = simple(&ctx, NodeId(10));
    assert_eq!(
        structure_events(&ev_dlg),
        vec![(
            dlg_el.as_raw(),
            StructureChangeType_ChildAdded,
            Some(rt(10)),
        )]
    );

    // Unmounting Dialog(10) + children emits only ChildRemoved(10) on root.
    let mut r_no_dlg = Node::new(Role::Window);
    r_no_dlg.set_children(vec![NodeId(20), NodeId(21)]);
    let ev_rm = apply_update(&ctx, vec![(NodeId(0), r_no_dlg)]);
    assert_eq!(
        structure_events(&ev_rm),
        vec![(root_raw, StructureChangeType_ChildRemoved, Some(rt(10)))]
    );

    // QueuedEvents::raise_with dispatches StructureChanged and continues after an error HRESULT.
    let el = simple(&ctx, NodeId(0));
    let mut seen = Vec::new();
    let mut seen_simple = 0usize;
    QueuedEvents::from_events(vec![
        QueuedEvent::StructureChanged {
            element: el.clone(),
            change_type: StructureChangeType_ChildrenInvalidated,
            runtime_id: None,
        },
        QueuedEvent::Simple {
            element: el,
            event_id: UIA_AutomationFocusChangedEventId,
        },
    ])
    .raise_with(
        |_, _| {
            seen_simple += 1;
            HResult::S_OK
        },
        |_, _, _, _| HResult::S_OK,
        None,
        |_, kind, rid| {
            seen.push((kind, rid));
            HResult::E_FAIL
        },
    );
    assert_eq!(seen, vec![(StructureChangeType_ChildrenInvalidated, None)]);
    assert_eq!(seen_simple, 1);
}

#[test]
fn separator_splitter_and_list_marker_uia_control_types_and_aria_roles() {
    use core::mem::ManuallyDrop;
    use rune_core::com::BStr;
    use rune_win32::Win32::System::Variant::VT_BSTR;
    use crate::Action;

    let as_str = |v: &ComVariant| {
        assert_eq!(v.vt(), VT_BSTR);
        // SAFETY: `vt()` was verified to be `VT_BSTR`; `ManuallyDrop` borrows without freeing.
        let bstr = ManuallyDrop::new(unsafe { BStr::from_raw(v.as_raw().Anonymous.Anonymous.Anonymous.bstrVal) });
        bstr.to_string_lossy()
    };

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
    let static_sep = Node::new(Role::Splitter);
    let mut focus_sep = Node::new(Role::Splitter);
    focus_sep.add_action(Action::Focus);
    focus_sep.set_numeric_value(0.5);
    let mut marker = Node::new(Role::ListMarker);
    marker.set_label("1.");

    let ctx = make_context(
        vec![(NodeId(0), root), (NodeId(1), static_sep), (NodeId(2), focus_sep), (NodeId(3), marker)],
        NodeId(0),
    );
    assert_eq!(as_i32(&get_prop(&ctx, NodeId(1), UIA_ControlTypePropertyId)), UIA_SeparatorControlTypeId);
    assert_eq!(as_str(&get_prop(&ctx, NodeId(1), UIA_AriaRolePropertyId)), "separator");
    assert_eq!(as_i32(&get_prop(&ctx, NodeId(2), UIA_ControlTypePropertyId)), UIA_ThumbControlTypeId);
    assert_eq!(as_str(&get_prop(&ctx, NodeId(2), UIA_AriaRolePropertyId)), "separator");
    // SAFETY: in-process COM provider call in unit test.
    assert!(unsafe { test_client::get_pattern_provider(&simple(&ctx, NodeId(2)), UIA_RangeValuePatternId) }.unwrap().is_some());
    assert_eq!(as_i32(&get_prop(&ctx, NodeId(3), UIA_ControlTypePropertyId)), UIA_TextControlTypeId);
    assert_eq!(get_prop(&ctx, NodeId(3), UIA_AriaRolePropertyId).vt(), VT_EMPTY);
}

#[test]
fn application_role_maps_to_uia_pane_and_application_aria_role() {
    use core::mem::ManuallyDrop;
    use rune_core::com::BStr;
    use rune_win32::Win32::System::Variant::VT_BSTR;

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut app = Node::new(Role::Application);
    app.set_label("Map");
    let ctx = make_context(vec![(NodeId(0), root), (NodeId(1), app)], NodeId(0));
    assert_eq!(as_i32(&get_prop(&ctx, NodeId(1), UIA_ControlTypePropertyId)), UIA_PaneControlTypeId);
    let aria = get_prop(&ctx, NodeId(1), UIA_AriaRolePropertyId);
    assert_eq!(aria.vt(), VT_BSTR);
    // SAFETY: `vt()` was verified to be `VT_BSTR`; `ManuallyDrop` borrows without freeing.
    let bstr = ManuallyDrop::new(unsafe { BStr::from_raw(aria.as_raw().Anonymous.Anonymous.Anonymous.bstrVal) });
    assert_eq!(bstr.to_string_lossy(), "application");
}

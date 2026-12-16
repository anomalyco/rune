//! Unit tests for Windows UIA adapter lifecycle, idle deactivation, `UiaRaiseNotificationEvent`
//! live announcements, `ChangeFlags::BOUNDS_OR_TRANSFORM` skips, `StringBuffer` pooling, and
//! item-first `size_of_set`.

#![allow(non_upper_case_globals)]

use std::mem::ManuallyDrop;
use std::ptr;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use rune_core::com::{BStr, ComPtr, HResult};
use rune_core::time::now;
use rune_win32::Win32::{
    Foundation::SysStringLen,
    UI::{Accessibility::*, WindowsAndMessaging::OBJID_CLIENT},
};

use super::com::{
    IRawElementProviderFragment, IRawElementProviderFragmentRoot, IRawElementProviderSimple,
    IScrollProvider, test_client,
};

use crate::{
    A11yTree, ActionRequest, ActivationHandler, Live, Node,
    NodeId, Rect, Role, TreeId, TreeInfo, TreeUpdate, UpdateKind,
};

use super::adapter::{Adapter, PROBE_DEACTIVATE_GRACE};
use super::changes::{
    AdapterChangeHandler, bstr_abi, notification_activity_id,
    notification_display_string, notification_processing_for_live, raise_notification_with,
    resolve_uia_raise_notification_event,
};
use super::context::{ActionHandlerNoMut, Context, WindowHandle};
use super::util::QueuedEvent;

struct DummyActionHandler;

impl ActionHandlerNoMut for DummyActionHandler {
    fn do_action(&self, _request: ActionRequest) {}
}

fn make_context(nodes: Vec<(NodeId, Node)>) -> Arc<Context> {
    let update = TreeUpdate {
        nodes,
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let tree = A11yTree::new(update, false);
    Context::new(
        WindowHandle(ptr::null_mut()),
        tree,
        Arc::new(DummyActionHandler),
        false,
    )
}

fn apply_update(context: &Arc<Context>, update: TreeUpdate) -> Vec<QueuedEvent> {
    let mut handler = AdapterChangeHandler::new(context);
    let mut tree = context.write_tree();
    tree.apply_update(update, &mut handler);
    handler.finish(&tree);
    handler.queue
}

fn notifications_in(
    events: &[QueuedEvent],
) -> Vec<(NotificationKind, NotificationProcessing, String, String)> {
    events
        .iter()
        .filter_map(|event| match event {
            QueuedEvent::Notification {
                kind,
                processing,
                display_string,
                activity_id,
                ..
            } => Some((
                *kind,
                *processing,
                display_string.to_string_lossy(),
                activity_id.to_string_lossy(),
            )),
            _ => None,
        })
        .collect()
}

fn has_legacy_live_region_event(events: &[QueuedEvent]) -> bool {
    events.iter().any(|event| {
        matches!(
            event,
            QueuedEvent::Simple {
                event_id: UIA_LiveRegionChangedEventId,
                ..
            }
        )
    })
}

#[test]
fn live_politeness_maps_to_expected_notification_processing() {
    assert_eq!(notification_processing_for_live(Live::Off), None);
    assert_eq!(
        notification_processing_for_live(Live::Polite),
        Some(NotificationProcessing_All)
    );
    assert_eq!(
        notification_processing_for_live(Live::Assertive),
        Some(NotificationProcessing_ImportantMostRecent)
    );
}

#[test]
fn notification_display_string_trims_zwsp_whitespace_and_rejects_blank() {
    let wide = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    assert_eq!(notification_display_string(&[]), None);
    assert_eq!(notification_display_string(&wide("   \t\r\n ")), None);
    assert_eq!(notification_display_string(&wide("\u{200B}")), None);
    assert_eq!(
        notification_display_string(&wide(" \u{200B}\u{200B} ")),
        None
    );

    let saved = notification_display_string(&wide("Save failed\u{200B}")).unwrap();
    assert_eq!(saved.to_string_lossy(), "Save failed");
    assert!(!bstr_abi(&saved).is_null());
    // SAFETY: `saved` is a valid non-empty BSTR allocated by `BStr::from_wide`.
    assert_eq!(unsafe { SysStringLen(saved.as_raw()) } as usize, saved.len());

    let padded =
        notification_display_string(&wide("\u{00A0}  Synced 3 notes \u{200B}\u{3000}")).unwrap();
    assert_eq!(padded.to_string_lossy(), "Synced 3 notes");

    let emoji = notification_display_string(&wide("😀 Done\u{200B}")).unwrap();
    assert_eq!(emoji.to_string_lossy(), "😀 Done");

    assert!(bstr_abi(&BStr::default()).is_null());
}

#[test]
fn notification_activity_id_is_non_empty_stable_and_distinct_per_node() {
    let a1 = notification_activity_id(NodeId(3));
    let a2 = notification_activity_id(NodeId(3));
    let b = notification_activity_id(NodeId(10));

    let a1_str = a1.to_string_lossy();
    let b_str = b.to_string_lossy();
    assert!(a1_str.starts_with("rune.a11y.live."));
    assert_eq!(a1_str.len(), "rune.a11y.live.".len() + 16);
    assert_eq!(a1, a2);
    assert_ne!(a1_str, b_str);
    assert!(!bstr_abi(&a1).is_null());
    // SAFETY: `a1` is a valid non-empty BSTR allocated by `BStr::new`.
    assert_eq!(unsafe { SysStringLen(a1.as_raw()) } as usize, a1.len());
}

#[test]
fn live_region_inserts_and_updates_queue_uia_notifications_with_politeness() {
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(3), NodeId(4)]);
    let mut announcer = Node::new(Role::Status);
    announcer.set_live(Live::Polite);
    let mut static_label = Node::new(Role::Label);
    static_label.set_value("Ready");
    static_label.set_live(Live::Off);

    let context = make_context(vec![
        (NodeId(0), root),
        (NodeId(3), announcer),
        (NodeId(4), static_label),
    ]);

    let mut ann1 = Node::new(Role::Status);
    ann1.set_live(Live::Assertive);
    ann1.set_label("Disk full");
    let ev1 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![(NodeId(3), ann1)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(!has_legacy_live_region_event(&ev1));
    let n1 = notifications_in(&ev1);
    assert_eq!(n1.len(), 1);
    assert_eq!(n1[0].0, NotificationKind_Other);
    assert_eq!(n1[0].1, NotificationProcessing_ImportantMostRecent);
    assert_eq!(n1[0].2, "Disk full");
    let announcer_activity = n1[0].3.clone();
    assert!(announcer_activity.starts_with("rune.a11y.live."));

    // Identical repeat with trailing ZWSP still queues notification with clean text.
    let mut ann2 = Node::new(Role::Status);
    ann2.set_live(Live::Assertive);
    ann2.set_label("Disk full\u{200B}");
    let ev2 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![(NodeId(3), ann2)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let n2 = notifications_in(&ev2);
    assert_eq!(n2.len(), 1);
    assert_eq!(n2[0].1, NotificationProcessing_ImportantMostRecent);
    assert_eq!(n2[0].2, "Disk full");
    assert_eq!(n2[0].3, announcer_activity);

    // Switch ANNOUNCER to Polite.
    let mut ann3 = Node::new(Role::Status);
    ann3.set_live(Live::Polite);
    ann3.set_label("Draft synced");
    let ev3 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![(NodeId(3), ann3)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let n3 = notifications_in(&ev3);
    assert_eq!(n3.len(), 1);
    assert_eq!(n3[0].1, NotificationProcessing_All);
    assert_eq!(n3[0].2, "Draft synced");
    assert_eq!(n3[0].3, announcer_activity);

    // Unrelated bounds update with identical label and live setting emits no notification.
    let mut ann4 = Node::new(Role::Status);
    ann4.set_live(Live::Polite);
    ann4.set_label("Draft synced");
    ann4.set_bounds(Rect { x0: 0.0, y0: 0.0, x1: 2.0, y1: 2.0 });
    let ev4 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![(NodeId(3), ann4)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(notifications_in(&ev4).is_empty());

    // Newly inserted Alert live node, blank live node, and Live::Off node.
    let mut root_updated = Node::new(Role::Window);
    root_updated.set_children(vec![
        NodeId(3),
        NodeId(4),
        NodeId(10),
        NodeId(11),
        NodeId(12),
    ]);
    let mut alert = Node::new(Role::Alert);
    alert.set_live(Live::Assertive);
    alert.set_label("Connection lost");
    let mut blank_live = Node::new(Role::Status);
    blank_live.set_live(Live::Polite);
    blank_live.set_label(" \u{200B} ");
    let mut off_node = Node::new(Role::Label);
    off_node.set_live(Live::Off);
    off_node.set_label("Static note");
    let ev5 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![
                (NodeId(0), root_updated),
                (NodeId(10), alert),
                (NodeId(11), blank_live),
                (NodeId(12), off_node),
            ],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    assert!(!has_legacy_live_region_event(&ev5));
    let n5 = notifications_in(&ev5);
    assert_eq!(n5.len(), 1);
    assert_eq!(n5[0].0, NotificationKind_Other);
    assert_eq!(n5[0].1, NotificationProcessing_ImportantMostRecent);
    assert_eq!(n5[0].2, "Connection lost");
    assert_ne!(n5[0].3, announcer_activity);

    // Existing node turning from Live::Off -> Live::Polite with unchanged value queues.
    let mut now_live = Node::new(Role::Label);
    now_live.set_value("Ready");
    now_live.set_live(Live::Polite);
    let ev6 = apply_update(
        &context,
        TreeUpdate {
            nodes: vec![(NodeId(4), now_live)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    let n6 = notifications_in(&ev6);
    assert_eq!(n6.len(), 1);
    assert_eq!(n6[0].1, NotificationProcessing_All);
    assert_eq!(n6[0].2, "Ready");
}

#[test]
fn raise_notification_with_uses_uia_api_and_falls_back_when_unavailable_or_unimplemented() {
    struct Captured {
        provider: usize,
        kind: NotificationKind,
        processing: NotificationProcessing,
        display: String,
        activity: String,
    }

    static CAPTURED: Mutex<Option<Captured>> = Mutex::new(None);

    unsafe extern "system" fn mock_ok(
        provider: *mut core::ffi::c_void,
        kind: NotificationKind,
        processing: NotificationProcessing,
        display_string: *mut core::ffi::c_void,
        activity_id: *mut core::ffi::c_void,
    ) -> HResult {
        // SAFETY: caller owns both non-null BSTR handles for the duration of the call;
        // `ManuallyDrop` borrows them without invoking `SysFreeString`.
        let display = ManuallyDrop::new(unsafe { BStr::from_raw(display_string.cast()) });
        // SAFETY: caller owns `activity_id` for this call; `ManuallyDrop` avoids `SysFreeString`.
        let activity = ManuallyDrop::new(unsafe { BStr::from_raw(activity_id.cast()) });
        *CAPTURED.lock().unwrap() = Some(Captured {
            provider: provider.addr(),
            kind,
            processing,
            display: display.to_string_lossy(),
            activity: activity.to_string_lossy(),
        });
        HResult::S_OK
    }

    unsafe extern "system" fn mock_not_impl(
        _provider: *mut core::ffi::c_void,
        _kind: NotificationKind,
        _processing: NotificationProcessing,
        _display_string: *mut core::ffi::c_void,
        _activity_id: *mut core::ffi::c_void,
    ) -> HResult {
        HResult::E_NOTIMPL
    }

    unsafe extern "system" fn mock_fail(
        _provider: *mut core::ffi::c_void,
        _kind: NotificationKind,
        _processing: NotificationProcessing,
        _display_string: *mut core::ffi::c_void,
        _activity_id: *mut core::ffi::c_void,
    ) -> HResult {
        HResult::E_FAIL
    }

    let context = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
    let root_id = context.read_tree().root_id();
    let element: ComPtr<IRawElementProviderSimple> =
        context.get_or_create_platform_node(root_id).unwrap().into_simple();
    let display = BStr::new("Saved").unwrap();
    let activity = notification_activity_id(root_id);

    *CAPTURED.lock().unwrap() = None;
    let mut fallback_called = false;
    raise_notification_with(
        &element,
        NotificationKind_Other,
        NotificationProcessing_ImportantMostRecent,
        &display,
        &activity,
        Some(mock_ok),
        |_, _| {
            fallback_called = true;
            Ok(())
        },
    )
    .unwrap();
    assert!(!fallback_called);
    let captured = CAPTURED.lock().unwrap().take().expect("mock_ok called");
    assert_eq!(captured.provider, element.as_raw().addr());
    assert_eq!(captured.kind, NotificationKind_Other);
    assert_eq!(
        captured.processing,
        NotificationProcessing_ImportantMostRecent
    );
    assert_eq!(captured.display, "Saved");
    assert_eq!(captured.activity, activity.to_string_lossy());

    let mut fallback_event = None;
    raise_notification_with(
        &element,
        NotificationKind_Other,
        NotificationProcessing_All,
        &display,
        &activity,
        None,
        |el, event_id| {
            assert_eq!(el.as_raw(), element.as_raw());
            fallback_event = Some(event_id);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(fallback_event, Some(UIA_LiveRegionChangedEventId));

    let mut fallback_event = None;
    raise_notification_with(
        &element,
        NotificationKind_Other,
        NotificationProcessing_All,
        &display,
        &activity,
        Some(mock_not_impl),
        |_, event_id| {
            fallback_event = Some(event_id);
            Ok(())
        },
    )
    .unwrap();
    assert_eq!(fallback_event, Some(UIA_LiveRegionChangedEventId));

    let mut fallback_called = false;
    let err = raise_notification_with(
        &element,
        NotificationKind_Other,
        NotificationProcessing_All,
        &display,
        &activity,
        Some(mock_fail),
        |_, _| {
            fallback_called = true;
            Ok(())
        },
    )
    .unwrap_err();
    assert!(!fallback_called);
    assert_eq!(err, HResult::E_FAIL);

    assert!(
        resolve_uia_raise_notification_event().is_some(),
        "uiautomationcore.dll on Windows 10 1709+ must export UiaRaiseNotificationEvent"
    );
}

#[test]
fn platform_nodes_shrinks_with_2x_hysteresis_after_removals() {
    let mut root = Node::new(Role::Window);
    let child_ids: Vec<NodeId> = (1..=256).map(NodeId).collect();
    root.set_children(child_ids.clone());
    let mut nodes = Vec::with_capacity(257);
    nodes.push((NodeId(0), root));
    for &id in &child_ids {
        nodes.push((id, Node::new(Role::Label)));
    }
    let context = make_context(nodes);
    for &id in &child_ids {
        let _ = context.get_or_create_platform_node(id).unwrap();
    }
    let peak_cap = context.platform_nodes_capacity();
    assert!(peak_cap >= 256, "expected peak capacity >= 256, got {peak_cap}");

    for &id in &child_ids[..250] {
        context.remove_platform_node(id);
    }
    let shrunk_cap = context.platform_nodes_capacity();
    assert!(
        shrunk_cap < peak_cap && shrunk_cap >= 64,
        "expected shrunk capacity in [64, {peak_cap}), got {shrunk_cap}",
    );
}

#[test]
fn try_deactivate_idle_respects_grace_listener_com_refs_and_reactivates() {
    struct AsyncActivation;
    impl ActivationHandler for AsyncActivation {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            None
        }
    }

    let mut adapter = Adapter::with_wrapped_action_handler(
        ptr::null_mut(),
        true,
        Arc::new(DummyActionHandler),
    );
    let grace = Duration::from_secs(10);
    let t0 = now();
    assert!(!adapter.is_active());
    assert!(adapter.try_deactivate_idle_at(t0 + grace, grace, false).is_none());

    let mut act = AsyncActivation;
    let res = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(res.is_some());
    drop(res);
    assert!(adapter.is_active());
    assert!(!adapter.has_tree_traversed());
    adapter.mark_tree_traversed_for_test();
    assert!(adapter.has_tree_traversed());

    let before_grace = now() + Duration::from_secs(5);
    assert!(adapter.try_deactivate_idle_at(before_grace, grace, false).is_none());
    assert!(adapter.is_active());

    let after_grace = now() + Duration::from_secs(15);
    assert!(adapter.try_deactivate_idle_at(after_grace, grace, true).is_none());
    assert!(adapter.is_active());

    drop(adapter.update_if_active(|| TreeUpdate {
        nodes: vec![(NodeId(0), Node::new(Role::Window))],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    }));
    let held = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(held.is_some());
    let after_held = now() + Duration::from_secs(20);
    assert!(
        adapter.try_deactivate_idle_at(after_held, grace, false).is_none(),
        "held external COM ref must block idle deactivation",
    );
    assert!(adapter.is_active());

    drop(held);
    let disconnect = adapter
        .try_deactivate_idle_at(after_held, grace, false)
        .expect("unreferenced idle adapter must deactivate");
    assert!(!adapter.is_active());
    disconnect();

    let res2 = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(res2.is_some());
    drop(res2);
    assert!(adapter.is_active());
    let dbg = format!("{adapter:?}");
    assert!(
        dbg.contains("is_host_focused: true"),
        "focus preserved across reactivation: {dbg}"
    );
}

#[test]
fn root_only_probe_deactivates_at_2s_while_traversed_client_stays_active() {
    struct AsyncActivation;
    impl ActivationHandler for AsyncActivation {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> {
            None
        }
    }

    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1)]);
    let mut btn = Node::new(Role::Button);
    btn.set_label("Run");
    btn.set_bounds(Rect::new(0.0, 0.0, 80.0, 24.0));
    let context = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn.clone())]);
    let root_id = context.read_tree().root_id();
    let root_simple = context.get_or_create_platform_node(root_id).unwrap().into_simple();
    let root_frag: ComPtr<IRawElementProviderFragment> = root_simple.cast().unwrap();
    let root_froot: ComPtr<IRawElementProviderFragmentRoot> = root_simple.cast().unwrap();
    // SAFETY: calling our in-process COM provider methods directly in a unit test.
    unsafe {
        let _ = test_client::provider_options(&root_simple).unwrap();
        let _ = test_client::get_property_value(&root_simple, UIA_NamePropertyId).unwrap();
        drop(test_client::get_pattern_provider(&root_simple, UIA_WindowPatternId));
        drop(test_client::get_focus(&root_froot));
        drop(test_client::navigate(&root_frag, NavigateDirection_Parent));
        let _ = test_client::bounding_rectangle(&root_frag).unwrap();
    }
    assert!(!context.has_tree_traversed());

    // SAFETY: calling our in-process COM provider method directly in a unit test.
    let child = unsafe { test_client::navigate(&root_frag, NavigateDirection_FirstChild) }
        .unwrap()
        .expect("root must have first child");
    assert!(context.has_tree_traversed());
    drop(child);

    let ctx_hit = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn.clone())]);
    let hit_froot: ComPtr<IRawElementProviderFragmentRoot> = ctx_hit
        .get_or_create_platform_node(NodeId(0)).unwrap().into_simple()
        .cast()
        .unwrap();
    // SAFETY: calling our in-process COM provider method directly in a unit test.
    drop(unsafe { test_client::element_provider_from_point(&hit_froot, 10.0, 10.0) });
    assert!(ctx_hit.has_tree_traversed());

    let mut btn_headless = Node::new(Role::Button);
    btn_headless.set_label("Run");
    let ctx_bounds = make_context(vec![(NodeId(0), root.clone()), (NodeId(1), btn_headless)]);
    let child_frag: ComPtr<IRawElementProviderFragment> = ctx_bounds
        .get_or_create_platform_node(NodeId(1)).unwrap().into_simple()
        .cast()
        .unwrap();
    // SAFETY: calling our in-process COM provider method directly in a unit test.
    let _ = unsafe { test_client::bounding_rectangle(&child_frag) }.unwrap();
    assert!(ctx_bounds.has_tree_traversed());
    drop(child_frag);
    assert!(ctx_bounds.try_take_if_unreferenced_when(false).is_none());
    assert!(ctx_bounds.try_take_if_unreferenced().is_some());

    let mut scroll_root = Node::new(Role::ScrollView);
    scroll_root.set_bounds(Rect::new(0.0, 0.0, 200.0, 100.0));
    scroll_root.set_scroll_y(10.0);
    scroll_root.set_scroll_y_min(0.0);
    scroll_root.set_scroll_y_max(100.0);
    let ctx_scroll = make_context(vec![(NodeId(0), scroll_root)]);
    let scroll_prov: ComPtr<IScrollProvider> = ctx_scroll
        .get_or_create_platform_node(NodeId(0)).unwrap().into_simple()
        .cast()
        .unwrap();
    // SAFETY: calling our in-process COM provider method directly in a unit test.
    let _ = unsafe { test_client::vertical_scroll_percent(&scroll_prov) }.unwrap();
    assert!(ctx_scroll.has_tree_traversed());

    let ctx_prop = make_context(vec![(NodeId(0), root), (NodeId(1), btn)]);
    let child_simple = ctx_prop.get_or_create_platform_node(NodeId(1)).unwrap().into_simple();
    // SAFETY: calling our in-process COM provider method directly in a unit test.
    let _ = unsafe { test_client::get_property_value(&child_simple, UIA_NamePropertyId) }.unwrap();
    assert!(ctx_prop.has_tree_traversed());

    let mut adapter = Adapter::with_wrapped_action_handler(
        ptr::null_mut(),
        true,
        Arc::new(DummyActionHandler),
    );
    let mut act = AsyncActivation;
    let grace = Duration::from_secs(10);
    let res = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(res.is_some());
    drop(res);
    assert!(adapter.is_active());
    assert!(!adapter.has_tree_traversed());

    let t_1s = now() + Duration::from_secs(1);
    assert!(adapter.try_deactivate_idle_at(t_1s, grace, true).is_none());
    let t_2s = now() + PROBE_DEACTIVATE_GRACE + Duration::from_millis(50);
    let disconnect = adapter
        .try_deactivate_idle_at(t_2s, grace, true)
        .expect("untraversed root-only probe must deactivate at +2 s even with clients_listening");
    assert!(!adapter.is_active());
    disconnect();

    let res2 = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(res2.is_some());
    drop(res2);
    adapter.mark_tree_traversed_for_test();
    let t_15s = now() + Duration::from_secs(15);
    assert!(adapter.try_deactivate_idle_at(t_15s, grace, true).is_none());
    assert!(adapter.is_active());
}

#[test]
fn disconnect_quiesces_cache_evicted_text_parent_not_recached_and_controller_for_grows() {
    use rune_win32::Win32::System::Variant::{VT_ARRAY, VT_UNKNOWN};
    use super::util::element_not_available;

    // 1. Removing a TextInput + its child TextRun must evict the parent and never recache it.
    let mut root = Node::new(Role::Window);
    root.set_children(vec![NodeId(1), NodeId(10), NodeId(11)]);
    let mut field = Node::new(Role::TextInput);
    field.set_children(vec![NodeId(2)]);
    let mut run = Node::new(Role::TextRun);
    run.set_value("hello");
    run.set_character_lengths(vec![1; 5]);
    let btn = Node::new(Role::Button);
    let panel = Node::new(Role::Region);

    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), field),
        (NodeId(2), run),
        (NodeId(10), btn),
        (NodeId(11), panel),
    ]);
    let _ = ctx.get_or_create_platform_node(NodeId(1)).unwrap();
    assert_eq!(ctx.platform_node_count(), 1);

    let mut root_without_field = Node::new(Role::Window);
    root_without_field.set_children(vec![NodeId(10), NodeId(11)]);
    let mut btn_controlling = Node::new(Role::Button);
    btn_controlling.set_controls(vec![NodeId(11)]);
    let events = apply_update(
        &ctx,
        TreeUpdate {
            nodes: vec![(NodeId(0), root_without_field), (NodeId(10), btn_controlling)],
            tree: None,
            tree_id: TreeId::ROOT,
            focus: NodeId(0),
            kind: UpdateKind::Incremental,
        },
    );
    // Parent TextInput (NodeId(1)) was evicted and NOT re-cached when its child TextRun detached.
    assert!(
        events.iter().all(|e| !matches!(e, QueuedEvent::Simple { event_id: UIA_Text_TextChangedEventId, .. })),
        "evicted TextInput must not emit TextChanged",
    );
    // Empty -> [NodeId(11)] controller_for transition must emit non-empty VT_ARRAY | VT_UNKNOWN.
    let ctrl_ev = events.iter().find_map(|e| match e {
        QueuedEvent::PropertyChanged { property_id, new_value, .. }
            if *property_id == UIA_ControllerForPropertyId => Some(new_value),
        _ => None,
    }).expect("empty -> non-empty controls must emit UIA_ControllerForPropertyId");
    assert_eq!(ctrl_ev.vt(), VT_ARRAY | VT_UNKNOWN);

    // 2. disconnect_and_take_all_providers quiesces the cache under its mutex.
    let drained = ctx.disconnect_and_take_all_providers();
    assert!(!drained.is_empty());
    assert_eq!(ctx.platform_node_count(), 0);
    assert_eq!(ctx.get_or_create_platform_node(NodeId(10)).err(), Some(element_not_available()));
    assert_eq!(ctx.get_or_create_placeholder_root().err(), Some(element_not_available()));
    assert_eq!(ctx.platform_node_count(), 0);
}

#[test]
fn platform_node_com_enforces_identity_law_and_shared_text2_slot() {
    use rune_core::com::{ComInterface, IUnknown};
    use super::com::*;

    let ctx = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
    let handle = ctx.get_or_create_platform_node(NodeId(0)).unwrap();
    let simple = handle.to_simple();
    let canonical_unk: ComPtr<IUnknown> = simple.cast().unwrap();
    assert_eq!(canonical_unk.as_raw(), simple.as_raw());

    fn assert_identity<I: ComInterface>(
        simple: &ComPtr<IRawElementProviderSimple>,
        canonical: &ComPtr<IUnknown>,
    ) -> ComPtr<I> {
        let iface: ComPtr<I> = simple.cast().unwrap();
        let back: ComPtr<IUnknown> = iface.cast().unwrap();
        assert_eq!(back.as_raw(), canonical.as_raw(), "COM identity violated");
        iface
    }

    let _ = assert_identity::<IRawElementProviderFragment>(&simple, &canonical_unk);
    let _ = assert_identity::<IRawElementProviderFragmentRoot>(&simple, &canonical_unk);
    let _ = assert_identity::<IToggleProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IInvokeProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IValueProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IRangeValueProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IScrollProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IScrollItemProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<ISelectionItemProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<ISelectionProvider>(&simple, &canonical_unk);
    let text1 = assert_identity::<ITextProvider>(&simple, &canonical_unk);
    let text2 = assert_identity::<ITextProvider2>(&simple, &canonical_unk);
    assert_eq!(text1.as_raw(), text2.as_raw(), "ITextProvider and ITextProvider2 share slot 11");
    let _ = assert_identity::<IExpandCollapseProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IWindowProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IGridItemProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<IGridProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<ITableItemProvider>(&simple, &canonical_unk);
    let _ = assert_identity::<ITableProvider>(&simple, &canonical_unk);
}
#[test]
fn platform_node_com_supports_agile_object_and_free_threaded_marshaler() {
    use rune_core::com::IUnknown;

    let ctx = make_context(vec![(NodeId(0), Node::new(Role::Window))]);
    let handle = ctx.get_or_create_platform_node(NodeId(0)).unwrap();
    let simple = handle.to_simple();
    let canonical_unk: ComPtr<IUnknown> = simple.cast().unwrap();
    let before_refs = handle.com_ref_count();

    let agile: ComPtr<test_client::IAgileObject> = simple.cast().unwrap();
    assert_eq!(agile.as_raw(), canonical_unk.as_raw());
    assert_eq!(handle.com_ref_count(), before_refs + 1);
    drop(agile);
    assert_eq!(handle.com_ref_count(), before_refs);

    // Query IMarshal from slot 0 and from a secondary slot (Fragment); verify single AddRef,
    // canonical COM identity through the aggregated FTM, and clean Release back to baseline.
    let marshal0: ComPtr<test_client::IMarshal> = simple.cast().unwrap();
    assert_eq!(handle.com_ref_count(), before_refs + 1);
    let marshal_unk: ComPtr<IUnknown> = marshal0.cast().unwrap();
    assert_eq!(marshal_unk.as_raw(), canonical_unk.as_raw());
    assert_eq!(handle.com_ref_count(), before_refs + 2);
    drop(marshal_unk);

    let frag: ComPtr<IRawElementProviderFragment> = simple.cast().unwrap();
    let marshal1: ComPtr<test_client::IMarshal> = frag.cast().unwrap();
    assert_eq!(marshal0.as_raw(), marshal1.as_raw(), "cached FTM pointer must be reused");
    assert_eq!(handle.com_ref_count(), before_refs + 3);
    drop((marshal0, marshal1, frag));
    assert_eq!(handle.com_ref_count(), before_refs);

    // ValueProvider::SetValue rejects null and unpaired-surrogate UTF-16 with E_INVALIDARG
    // and accepts valid UTF-16.
    let val_prov: ComPtr<super::com::IValueProvider> = simple.cast().unwrap();
    let bad_surrogate: [u16; 2] = [0xD800, 0];
    let ok_wide: [u16; 4] = [b'o' as u16, b'k' as u16, b'!' as u16, 0];
    // SAFETY: in-process COM provider call in unit test.
    unsafe {
        assert_eq!(test_client::value_set_value(&val_prov, ptr::null()), Err(HResult::E_INVALIDARG));
        assert_eq!(
            test_client::value_set_value(&val_prov, bad_surrogate.as_ptr()),
            Err(HResult::E_INVALIDARG)
        );
        test_client::value_set_value(&val_prov, ok_wide.as_ptr()).unwrap();
    }
}

#[test]
fn placeholder_ignores_incremental_updates_and_focus_without_leaking_node_zero() {
    use crate::SharedA11yTree;
    struct AsyncActivation;
    impl ActivationHandler for AsyncActivation {
        fn request_initial_tree(&mut self) -> Option<TreeUpdate> { None }
    }
    let full = || TreeUpdate {
        nodes: vec![(NodeId(0), Node::new(Role::Window))],
        tree: Some(TreeInfo::new(NodeId(0))),
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Full,
    };
    let mut adapter =
        Adapter::with_wrapped_action_handler(ptr::null_mut(), false, Arc::new(DummyActionHandler));
    let mut act = AsyncActivation;
    let held = adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut act);
    assert!(held.is_some() && adapter.is_placeholder() && adapter.cached_platform_node_count() == 0);
    let inc = adapter.update_if_active(|| TreeUpdate {
        nodes: vec![(NodeId(1), Node::new(Role::Button))],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(0),
        kind: UpdateKind::Incremental,
    });
    assert!(inc.is_none() && adapter.is_placeholder() && adapter.cached_platform_node_count() == 0);
    assert!(adapter.update_window_focus_state(true).is_none());
    assert!(adapter.is_placeholder() && adapter.cached_platform_node_count() == 0);
    assert!(format!("{adapter:?}").contains("is_host_focused: true"));
    let mut shared = SharedA11yTree::new(A11yTree::new(full(), false));
    assert!(adapter.commit_shared_delta(&mut shared, &mut |_, _| {}).is_none());
    assert!(adapter.is_placeholder() && adapter.cached_platform_node_count() == 0);
    drop(adapter.update_if_active(full));
    assert!(!adapter.is_placeholder() && format!("{adapter:?}").contains("is_host_focused: true"));
    drop(held);
}

#[test]
fn wrapper_overflows_unwraps_range_set_value_and_null_hwnd_client_top_left_are_guarded() {
    use super::com::{IRangeValueProvider, IValueProvider};
    use super::util::{client_top_left, element_not_available, element_not_enabled};
    use super::wrapper::NodeWrapper;
    let mk = |role: Role, f: fn(&mut Node)| { let mut n = Node::new(role); f(&mut n); n };
    let mut root = Node::new(Role::Window);
    root.set_children((1..=12).map(NodeId).collect::<Vec<_>>());
    let ctx = make_context(vec![
        (NodeId(0), root),
        (NodeId(1), mk(Role::ListItem, |n| n.set_position_in_set(i32::MAX as usize))),
        (NodeId(2), mk(Role::ListItem, |n| n.set_position_in_set(usize::MAX))),
        (NodeId(3), mk(Role::ListItem, |n| n.set_position_in_set(i32::MAX as usize - 1))),
        (NodeId(4), mk(Role::Heading, |n| n.set_level(usize::MAX))),
        (NodeId(5), Node::new(Role::Heading)),
        (NodeId(6), mk(Role::Slider, |n| {
            n.set_numeric_value(f64::NAN); n.set_min_numeric_value(f64::NEG_INFINITY);
            n.set_max_numeric_value(f64::INFINITY); n.set_numeric_value_step(f64::NAN);
        })),
        (NodeId(7), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_min_numeric_value(0.0); n.set_max_numeric_value(10.0); })),
        (NodeId(8), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_read_only(); })),
        (NodeId(9), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_disabled(); })),
        (NodeId(10), mk(Role::Slider, |n| { n.set_numeric_value(5.0); n.set_min_numeric_value(10.0); n.set_max_numeric_value(0.0); })),
        (NodeId(11), mk(Role::TextInput, |n| n.set_read_only())),
        (NodeId(12), mk(Role::Button, |n| n.set_bounds(Rect::new(0.0, 0.0, 10.0, 10.0)))),
    ]);
    assert_eq!(client_top_left(WindowHandle(ptr::null_mut())).err(), Some(element_not_available()));
    assert_eq!(ctx.client_top_left().err(), Some(element_not_available()));
    {
        let tree = ctx.read_tree();
        let w = |id| {
            let (n, mut b) = (tree.node_by_id(NodeId(id)).unwrap(), Vec::new());
            let r = NodeWrapper { node: &n, string_buffer: &mut b };
            (r.position_in_set(), r.heading_level(), r.is_range_value_pattern_supported(),
             r.numeric_value(), r.min_numeric_value(), r.max_numeric_value(),
             r.numeric_value_step(), r.toggle_state())
        };
        assert_eq!((w(1).0, w(2).0, w(3).0), (None, None, Some(i32::MAX)));
        assert_eq!((w(4).1, w(5).1), (Some(HeadingLevel1 + 8), Some(HeadingLevel1 + 1)));
        assert_eq!(w(6), (None, None, false, 0.0, 0.0, 0.0, 0.0, ToggleState_Off));
        assert_eq!(w(12).3, 0.0);
    }
    let simple = |id| ctx.get_or_create_platform_node(NodeId(id)).unwrap().into_simple();
    let rv = |id| -> ComPtr<IRangeValueProvider> { simple(id).cast().unwrap() };
    let (s, ro_s, dis_s, inv_s) = (rv(7), rv(8), rv(9), rv(10));
    let ro_vp: ComPtr<IValueProvider> = simple(11).cast().unwrap();
    let b_frag: ComPtr<IRawElementProviderFragment> = simple(12).cast().unwrap();
    let froot: ComPtr<IRawElementProviderFragmentRoot> = simple(0).cast().unwrap();
    let ok_wide: [u16; 2] = [b'x' as u16, 0];
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        for bad in [f64::NAN, f64::INFINITY, -1.0, 11.0] {
            assert_eq!((s.vtbl().SetValue)(s.as_raw(), bad), HResult::E_INVALIDARG);
        }
        assert_eq!((s.vtbl().SetValue)(s.as_raw(), 5.0), HResult::S_OK);
        assert_eq!((ro_s.vtbl().SetValue)(ro_s.as_raw(), 5.0), element_not_enabled());
        assert_eq!((dis_s.vtbl().SetValue)(dis_s.as_raw(), 5.0), element_not_enabled());
        assert_eq!((inv_s.vtbl().SetValue)(inv_s.as_raw(), 5.0), HResult::S_OK);
        assert_eq!(test_client::value_set_value(&ro_vp, ok_wide.as_ptr()), Err(element_not_enabled()));
        assert_eq!(test_client::bounding_rectangle(&b_frag).err(), Some(element_not_available()));
        assert!(test_client::element_provider_from_point(&froot, f64::NAN, 0.0).unwrap().is_none());
        assert_eq!(test_client::element_provider_from_point(&froot, 1.0, 1.0).err(), Some(element_not_available()));
    }
}

#[test]
fn range_compare_matches_boundary_runs_clamped_long_offsets_self_compare_and_disconnect() {
    use super::com::ITextProvider;
    use super::text::PlatformRange;
    use super::util::{element_not_available, invalid_arg};
    use crate::{TextSelection, text::WeakPosition};
    let mk_long = |id, val: &str| {
        let mut f = Node::new(Role::MultilineTextInput);
        f.set_value(val);
        let z = WeakPosition { node: NodeId(id), character_index: 0 };
        f.set_text_selection(TextSelection { anchor: z, focus: z });
        f
    };
    let mk_ctx = || {
        let (mut root, mut input) = (Node::new(Role::Window), Node::new(Role::TextInput));
        root.set_children(vec![NodeId(1), NodeId(2), NodeId(3)]);
        input.set_children(vec![NodeId(10), NodeId(11)]);
        let (mut r0, mut r1) = (Node::new(Role::TextRun), Node::new(Role::TextRun));
        r0.set_value("ab"); r0.set_character_lengths(vec![1, 1]); r0.set_next_on_line(NodeId(11));
        r1.set_value("cd"); r1.set_character_lengths(vec![1, 1]); r1.set_previous_on_line(NodeId(10));
        make_context(vec![
            (NodeId(0), root), (NodeId(1), input), (NodeId(10), r0), (NodeId(11), r1),
            (NodeId(2), mk_long(2, "a\u{00E9}")), (NodeId(3), mk_long(3, "hi")),
        ])
    };
    let (ctx, ctx_b) = (mk_ctx(), mk_ctx());
    let (weak, weak_b) = (Arc::downgrade(&ctx), Arc::downgrade(&ctx_b));
    let (r_a, r_b) = {
        let tree = ctx.read_tree();
        let mid = tree.node_by_id(NodeId(1)).unwrap().document_start().forward_to_character_start().forward_to_character_start();
        let (a, b) = (mid.to_degenerate_range(), mid.biased_to_end().to_degenerate_range());
        assert!(a != b);
        (PlatformRange::new(&weak, a).into_com(), PlatformRange::new(&weak, b).into_com())
    };
    let lng = |w: &std::sync::Weak<Context>, id, a, b| PlatformRange::new_long(w, NodeId(id), a, b).into_com();
    let (l_raw, l_norm, l_inv, l_end) = (lng(&weak, 2, 2, 99), lng(&weak, 2, 1, 3), lng(&weak, 2, 99, 2), lng(&weak, 2, 3, 3));
    let (l_mv, l_other, l_dead, l_b) = (lng(&weak, 2, 0, 0), lng(&weak, 3, 0, 1), lng(&weak, 99, 0, 1), lng(&weak_b, 2, 1, 3));
    let tp: ComPtr<ITextProvider> = ctx.get_or_create_platform_node(NodeId(2)).unwrap().into_simple().cast().unwrap();
    let (st, en) = (TextPatternRangeEndpoint_Start, TextPatternRangeEndpoint_End);
    // SAFETY: in-process COM provider calls in unit test.
    unsafe {
        assert_eq!(test_client::range_compare(&r_a, &r_b), Ok(true));
        assert_eq!(test_client::range_compare(&r_a, &r_a), Ok(true));
        assert_eq!(test_client::range_compare_endpoints(&r_a, st, &r_b, st), Ok(0));
        assert_eq!(test_client::range_compare_endpoints(&r_a, st, &r_a, en), Ok(0));
        assert_eq!(test_client::range_compare(&l_raw, &l_norm), Ok(true));
        assert_eq!(test_client::range_compare(&l_inv, &l_end), Ok(true));
        assert_eq!(test_client::range_compare(&l_raw, &l_raw), Ok(true));
        assert_eq!(test_client::range_compare_endpoints(&l_raw, st, &l_norm, st), Ok(0));
        assert_eq!(test_client::range_compare_endpoints(&l_inv, en, &l_end, en), Ok(0));
        assert_eq!(test_client::range_compare_endpoints(&l_raw, st, &l_raw, en), Ok(-1));
        test_client::range_move_endpoint_by_range(&l_mv, en, &l_inv, en).unwrap();
        assert_eq!(test_client::range_compare_endpoints(&l_mv, en, &l_end, en), Ok(0));
        assert_eq!(test_client::range_compare(&l_norm, &l_other), Ok(false));
        assert_eq!(test_client::range_compare_endpoints(&l_norm, st, &l_other, st), Err(invalid_arg()));
        assert_eq!(test_client::range_compare(&l_norm, &l_b), Ok(false));
        assert_eq!(test_client::range_compare_endpoints(&l_norm, st, &l_b, st), Err(invalid_arg()));
        assert_eq!(test_client::range_compare(&l_norm, &l_dead), Err(element_not_available()));
        assert_eq!(test_client::range_compare(&l_dead, &l_dead), Err(element_not_available()));
        assert_eq!(test_client::range_compare(&l_b, &l_dead), Err(element_not_available()));
        let mut out = ptr::null_mut();
        assert_eq!((tp.vtbl().RangeFromPoint)(tp.as_raw(), UiaPoint { x: f64::NAN, y: 0.0 }, &mut out), invalid_arg());
        ctx.mark_disconnected();
        assert_eq!(test_client::range_compare(&r_a, &r_a), Err(element_not_available()));
        assert_eq!(test_client::range_compare(&l_norm, &l_b), Err(element_not_available()));
        assert_eq!(test_client::range_compare(&l_b, &l_norm), Err(element_not_available()));
        assert_eq!(test_client::range_compare_endpoints(&r_a, st, &r_a, en), Err(element_not_available()));
    }
}

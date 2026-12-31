//! Headless tests for the Windows UI Automation host-focus state machine and adapter updates.

use std::cell::Cell;
use std::sync::Arc;
use std::sync::atomic::Ordering;

use rune_a11y::{Action as Ak, ActionRequest, TreeId};
use rune_win32::Win32::UI::WindowsAndMessaging::{
    OBJID_CLIENT, WA_ACTIVE, WA_CLICKACTIVE, WA_INACTIVE, WM_ACTIVATE, WM_ACTIVATEAPP, WM_KILLFOCUS,
    WM_SETFOCUS,
};

use std::time::Duration;

use super::{
    FocusEffect, FocusEvent, HostFocus, IDLE_DEACTIVATE_GRACE, IDLE_RECHECK_INTERVAL, IdleProbe,
    IdleProbeEffect, IdleProbeEvent, NativeFocus, PROBE_DEACTIVATE_GRACE, ROOT_WINEVENT_INTERVAL,
    RootWinEventState, SharedState, flush_pending_focus, focus_event_for_message,
    handle_focus_message, handle_wm_getobject_with, notify_events, step, step_idle_probe,
    try_deactivate_idle_with, update_with,
};
use crate::a11y::{Actions, Activation, AccessibilityLink};
use crate::machine::Effects;
use crate::{Cx, El, Env, Runtime, TextEdit, col, row, text, text_input};

#[derive(Default)]
struct Form {
    name: TextEdit,
    presses: u32,
}

fn form_view(s: &Form, _: &mut Cx<Form>) -> El {
    col().w_full().gap(8.0)
        .child(row().key("save").role("button").focusable(true).on_press(|s: &mut Form| s.presses += 1).child(text("Save")))
        .child(text_input(&s.name, crate::tok::type_::BODY).key("name").label("Name").single_line().w(200.0).on_edit(|s: &mut Form| &mut s.name))
}

fn form_rt() -> Runtime<Form> {
    let mut rt = Runtime::new(Form::default(), form_view, (320.0, 200.0), Env::new(true, 1.0));
    rt.frame(0.0);
    rt
}

fn focus_request(rt: &Runtime<Form>, key: &str) -> ActionRequest {
    let tree = rt.accessibility_tree();
    let (id, _) = tree.nodes.iter().find(|(_, n)| n.author_id() == Some(key)).expect("keyed node");
    ActionRequest { action: Ak::Focus, target_tree: TreeId::ROOT, target_node: *id, data: None }
}

/// Inspects AccessKit's own `is_window_focused` / `is_host_focused` flag directly through its
/// `Debug` representation, without opening a native window.
fn adapter_is_host_focused(shared: &SharedState) -> bool {
    let dbg = format!("{:?}", shared.state.lock().unwrap().adapter);
    if dbg.contains("is_window_focused: ") {
        return dbg.contains("is_window_focused: true");
    }
    assert!(dbg.contains("is_host_focused: "), "unexpected Adapter Debug output: {dbg}");
    let is_true = dbg.contains("is_host_focused: true");
    let is_false = dbg.contains("is_host_focused: false");
    assert_ne!(is_true, is_false, "Tree state and next_state disagreed on is_host_focused: {dbg}");
    is_true
}

fn make_shared(hwnd: isize, native: NativeFocus) -> (SharedState, AccessibilityLink) {
    let link = AccessibilityLink::with_wake(Arc::new(|| {}));
    let shared = SharedState::new(hwnd, native, Activation(link.shared.clone()), Actions(link.shared.clone()));
    (shared, link)
}

fn activate_tree(shared: &SharedState, hwnd: isize, link: &mut AccessibilityLink, rt: &mut Runtime<Form>, sample: &impl Fn(isize) -> NativeFocus) -> usize {
    // Transition AccessKit from Inactive -> Placeholder as WM_GETOBJECT does, without calling
    // UiaReturnRawElementProvider on a synthetic HWND.
    let result = {
        let mut s = shared.state.lock().unwrap();
        let s = &mut *s;
        s.adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut s.activation)
    };
    assert!(result.is_some(), "OBJID_CLIENT must activate the adapter");
    drop(result);
    let initial = link.service(rt, "Form").expect("initial full tree");
    let mut raised = 0usize;
    update_with(shared, hwnd, initial, sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok(), "RefCell borrow must be released before raising UIA events");
        raised += 1;
        drop(events);
    });
    raised
}

#[test]
fn background_window_activated_via_activateapp_gains_host_focus_and_raises_event() {
    let hwnd: isize = 0x1001;
    let other: isize = 0x2002;
    let foreground = Cell::new(other);
    let thread_focus = Cell::new(hwnd);
    let sample = |h: isize| NativeFocus::from_handles(h, foreground.get(), thread_focus.get());

    // 1. Window created behind another foreground process while its own thread retained focus.
    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Unfocused);
    assert!(!adapter_is_host_focused(&shared));

    // 2. UIA queries the background window and receives the initial tree while still unfocused.
    let initial_raises = activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    assert_eq!(initial_raises, 0, "unfocused background window must not raise a focus event on activation");
    assert!(!adapter_is_host_focused(&shared));

    // 3. First foreground activation arrives via WM_ACTIVATEAPP(TRUE) with retained thread focus,
    //    and no second WM_SETFOCUS.
    foreground.set(hwnd);
    let mut activate_raises = 0usize;
    handle_focus_message(&shared, hwnd, WM_ACTIVATEAPP, 1, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok(), "RefCell borrow must be released before raising focus event");
        activate_raises += 1;
        drop(events);
    });
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Focused);
    assert!(adapter_is_host_focused(&shared), "foreground activation must mark AccessKit host focused");
    assert_eq!(activate_raises, 1, "activating into the foreground must raise the UIA focus-changed event");

    // 4. UIA SetFocus on the text input updates the tree while host focus stays true.
    let req = focus_request(&rt, "name");
    assert!(rt.a11y_action(&req));
    rt.frame(0.0);
    let delta = link.service(&mut rt, "Form").expect("focus move delta");
    let mut move_raises = 0usize;
    update_with(&shared, hwnd, delta, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok());
        move_raises += 1;
        drop(events);
    });
    assert!(adapter_is_host_focused(&shared));
    assert_eq!(move_raises, 1);
}

#[test]
fn nested_focus_message_during_borrow_reconciles_on_update_and_raises_outside_borrow() {
    let hwnd: isize = 0x1001;
    let other: isize = 0x2002;
    let foreground = Cell::new(other);
    let thread_focus = Cell::new(hwnd);
    let sample = |h: isize| NativeFocus::from_handles(h, foreground.get(), thread_focus.get());

    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    assert!(!adapter_is_host_focused(&shared));

    // Hold a mutable borrow to simulate a nested native focus message arriving mid-borrow.
    foreground.set(hwnd);
    {
        let _held = shared.state.lock().unwrap();
        handle_focus_message(&shared, hwnd, WM_ACTIVATEAPP, 1, &sample, &mut |events| drop(events));
        assert!(shared.reconcile_pending.load(Ordering::Acquire), "dropped borrow must record pending reconciliation");
    }

    // Delivering the next tree update reconciles host focus first and raises both events after
    // releasing the RefCell borrow.
    let req = focus_request(&rt, "name");
    assert!(rt.a11y_action(&req));
    rt.frame(0.0);
    let delta = link.service(&mut rt, "Form").expect("focus move delta");
    let mut raises = 0usize;
    update_with(&shared, hwnd, delta, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok(), "RefCell borrow must be released before raising");
        raises += 1;
        drop(events);
    });
    assert!(!shared.reconcile_pending.load(Ordering::Acquire));
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Focused);
    assert!(adapter_is_host_focused(&shared));
    assert_eq!(raises, 2, "reconciled host focus and the tree update must both raise");
}

#[test]
fn foreground_window_focus_moves_and_lose_regain_keep_working() {
    let hwnd: isize = 0x1001;
    let other: isize = 0x2002;
    let foreground = Cell::new(hwnd);
    let thread_focus = Cell::new(hwnd);
    let sample = |h: isize| NativeFocus::from_handles(h, foreground.get(), thread_focus.get());

    // Made in the foreground: focused from the start.
    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Focused);
    assert!(adapter_is_host_focused(&shared));
    let initial_raises = activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    assert_eq!(initial_raises, 1, "foreground window raises initial focus event");
    assert!(adapter_is_host_focused(&shared));

    // Focus moves between elements while in the foreground.
    for key in ["save", "name"] {
        let req = focus_request(&rt, key);
        assert!(rt.a11y_action(&req));
        rt.frame(0.0);
        let delta = link.service(&mut rt, "Form").expect("focus delta");
        let mut raises = 0usize;
        update_with(&shared, hwnd, delta, &sample, &mut |events| {
            raises += 1;
            drop(events);
        });
        assert!(adapter_is_host_focused(&shared));
        assert_eq!(raises, 1);
    }

    // Window loses foreground to another process.
    foreground.set(other);
    thread_focus.set(0);
    handle_focus_message(&shared, hwnd, WM_KILLFOCUS, 0, &sample, &mut |events| drop(events));
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Unfocused);
    assert!(!adapter_is_host_focused(&shared));

    // Window regains foreground via WM_ACTIVATEAPP + WM_SETFOCUS: raises once, not twice.
    foreground.set(hwnd);
    thread_focus.set(hwnd);
    let mut raises = 0usize;
    handle_focus_message(&shared, hwnd, WM_ACTIVATEAPP, 1, &sample, &mut |events| {
        raises += 1;
        drop(events);
    });
    handle_focus_message(&shared, hwnd, WM_SETFOCUS, 0, &sample, &mut |events| {
        raises += 1;
        drop(events);
    });
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Focused);
    assert!(adapter_is_host_focused(&shared));
    assert_eq!(raises, 1, "redundant WM_SETFOCUS after WM_ACTIVATEAPP must not re-update");
}

#[test]
fn second_window_tracks_foreground_and_focus_independently() {
    let h1: isize = 0x1001;
    let h2: isize = 0x1002;
    let other: isize = 0x2002;
    let foreground = Cell::new(h1);
    let thread_focus = Cell::new(h1);
    let sample = |h: isize| NativeFocus::from_handles(h, foreground.get(), thread_focus.get());

    let mut rt1 = form_rt();
    let mut rt2 = form_rt();
    let (s1, mut l1) = make_shared(h1, sample(h1));
    let (s2, mut l2) = make_shared(h2, sample(h2));
    activate_tree(&s1, h1, &mut l1, &mut rt1, &sample);
    activate_tree(&s2, h2, &mut l2, &mut rt2, &sample);
    assert!(adapter_is_host_focused(&s1));
    assert!(!adapter_is_host_focused(&s2));

    // Switch within the same process from window 1 to window 2.
    foreground.set(h2);
    thread_focus.set(h2);
    handle_focus_message(&s1, h1, WM_KILLFOCUS, h2 as usize, &sample, &mut |events| drop(events));
    handle_focus_message(&s2, h2, WM_SETFOCUS, h1 as usize, &sample, &mut |events| drop(events));
    assert!(!adapter_is_host_focused(&s1));
    assert!(adapter_is_host_focused(&s2));

    // Another app takes foreground, then user activates window 2 back: Windows broadcasts
    // WM_ACTIVATEAPP(TRUE) to every top-level window in our process, but only window 2 owns
    // foreground and thread focus.
    foreground.set(other);
    handle_focus_message(&s2, h2, WM_ACTIVATEAPP, 0, &sample, &mut |events| drop(events));
    handle_focus_message(&s1, h1, WM_ACTIVATEAPP, 0, &sample, &mut |events| drop(events));
    assert!(!adapter_is_host_focused(&s1));
    assert!(!adapter_is_host_focused(&s2));

    foreground.set(h2);
    thread_focus.set(h2);
    let mut s1_raises = 0usize;
    let mut s2_raises = 0usize;
    handle_focus_message(&s1, h1, WM_ACTIVATEAPP, 1, &sample, &mut |events| {
        s1_raises += 1;
        drop(events);
    });
    handle_focus_message(&s2, h2, WM_ACTIVATEAPP, 1, &sample, &mut |events| {
        s2_raises += 1;
        drop(events);
    });
    assert!(!adapter_is_host_focused(&s1), "inactive sibling must stay unfocused on broadcast WM_ACTIVATEAPP");
    assert_eq!(s1_raises, 0);
    assert!(adapter_is_host_focused(&s2));
    assert_eq!(s2_raises, 1);
}

#[test]
fn state_machine_requires_both_foreground_and_thread_focus() {
    let fg_only = NativeFocus { foreground: true, thread_focus: false };
    let thread_only = NativeFocus { foreground: false, thread_focus: true };
    let both = NativeFocus { foreground: true, thread_focus: true };

    assert_eq!(HostFocus::from_native(fg_only), HostFocus::Unfocused);
    assert_eq!(HostFocus::from_native(thread_only), HostFocus::Unfocused);
    assert_eq!(HostFocus::from_native(both), HostFocus::Focused);

    // Background WM_SETFOCUS must not claim host focus while another process is foreground.
    let mut state = HostFocus::Unfocused;
    assert_eq!(step(&mut state, FocusEvent::SetFocus(thread_only)), Effects::none());
    assert_eq!(state, HostFocus::Unfocused);

    // WM_ACTIVATE(WA_ACTIVE) while foreground & retained thread focus moves to Focused.
    let ev = focus_event_for_message(WM_ACTIVATE, WA_ACTIVE as usize, || both).unwrap();
    assert_eq!(step(&mut state, ev), Effects::one(FocusEffect::UpdateAdapter(true)));
    assert_eq!(state, HostFocus::Focused);

    // Minimized WM_ACTIVATE (HIWORD != 0) or WA_INACTIVE moves to Unfocused.
    let minimized = (WA_CLICKACTIVE as usize) | (1usize << 16);
    let ev = focus_event_for_message(WM_ACTIVATE, minimized, || both).unwrap();
    assert_eq!(step(&mut state, ev), Effects::one(FocusEffect::UpdateAdapter(false)));
    assert_eq!(state, HostFocus::Unfocused);

    // Re-focus, then WM_ACTIVATE(WA_INACTIVE) moves to Unfocused.
    assert_eq!(step(&mut state, FocusEvent::Reconcile(both)), Effects::one(FocusEffect::UpdateAdapter(true)));
    let ev = focus_event_for_message(WM_ACTIVATE, WA_INACTIVE as usize, || both).unwrap();
    assert_eq!(step(&mut state, ev), Effects::one(FocusEffect::UpdateAdapter(false)));
    assert_eq!(state, HostFocus::Unfocused);
}

#[test]
fn deferred_focus_flushes_after_borrow_and_reentrant_killfocus_during_raise_applies() {
    let hwnd: isize = 0x1001;
    let other: isize = 0x2002;
    let foreground = Cell::new(other);
    let thread_focus = Cell::new(hwnd);
    let sample = |h: isize| NativeFocus::from_handles(h, foreground.get(), thread_focus.get());

    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);

    // Nested WM_ACTIVATEAPP(TRUE) during a borrow defers reconciliation.
    foreground.set(hwnd);
    {
        let _held = shared.state.lock().unwrap();
        handle_focus_message(&shared, hwnd, WM_ACTIVATEAPP, 1, &sample, &mut |events| drop(events));
        assert!(shared.reconcile_pending.load(Ordering::Acquire));
    }

    // Flushing after the borrow raises outside the borrow, so a re-entrant WM_KILLFOCUS pumped
    // by UIA during raise applies immediately without dropping or panicking.
    let mut raises = 0usize;
    flush_pending_focus(&shared, hwnd, &sample, &mut |events| {
        raises += 1;
        drop(events);
        foreground.set(other);
        thread_focus.set(0);
        handle_focus_message(&shared, hwnd, WM_KILLFOCUS, 0, &sample, &mut |nested| drop(nested));
    });
    assert_eq!(raises, 1);
    assert!(!shared.reconcile_pending.load(Ordering::Acquire));
    assert_eq!(shared.state.lock().unwrap().focus, HostFocus::Unfocused);
    assert!(!adapter_is_host_focused(&shared));
}

#[test]
fn rune_a11y_windows_exposes_table_headers() {
    let node_rs = include_str!("../../../rune-a11y/src/windows/node.rs").replace("\r\n", "\n");
    let patterns_rs = include_str!("../../../rune-a11y/src/windows/patterns.rs").replace("\r\n", "\n");
    let table_rs = include_str!("../../../rune-a11y/src/windows/table_scroll.rs").replace("\r\n", "\n");
    let util_rs = include_str!("../../../rune-a11y/src/windows/util.rs").replace("\r\n", "\n");
    let combined = format!("{node_rs}\n{patterns_rs}\n{table_rs}\n{util_rs}");

    for needle in [
        "ITableItemProvider",
        "ITableProvider",
        "UIA_TableItemPatternId",
        "UIA_TablePatternId",
        "UIA_TableRowOrColumnMajorPropertyId",
        "GetRowHeaderItems: table_item_get_row_header_items,",
        "GetColumnHeaderItems: table_item_get_column_header_items,",
        "GetRowHeaders: table_get_row_headers,",
        "GetColumnHeaders: table_get_column_headers,",
        "RowOrColumnMajor_RowMajor",
        "RowOrColumnMajor: table_row_or_column_major,",
        "prop_getter!(table_row_or_column_major, 17, UIA_TablePatternId, table_row_or_column_major, RowOrColumnMajor);",
    ] {
        assert!(
            combined.contains(needle),
            "crates/rune-a11y/src/windows must implement `{needle}`"
        );
    }
}

#[test]
fn rune_table_with_spanning_headers_emits_windows_table_metadata() {
    use rune_a11y::Role;

    fn table_view(_: &(), _: &mut Cx<()>) -> El {
        col().size(480.0, 240.0).child(
            col().key("sales_table").role("table").label("Quarterly sales").row_count(4).column_count(3)
                .child(
                    col().role("rowgroup")
                        .child(
                            row().role("row").row_index(1)
                                .child(text("Metric").key("ch_metric").role("columnheader").column_index(1).row_span(2))
                                .child(text("Q1").key("ch_q1").role("columnheader").column_index(2).column_span(2)),
                        )
                        .child(
                            row().role("row").row_index(2)
                                .child(text("Jan").key("ch_jan").role("columnheader").column_index(2))
                                .child(text("Feb").key("ch_feb").role("columnheader").column_index(3)),
                        ),
                )
                .child(
                    col().role("rowgroup")
                        .child(
                            row().role("row").row_index(3)
                                .child(text("Revenue").key("rh_rev").role("rowheader").column_index(1).row_span(2))
                                .child(text("100").key("c_jan").role("cell").column_index(2))
                                .child(text("120").key("c_feb").role("cell").column_index(3)),
                        )
                        .child(
                            row().role("row").row_index(4)
                                .child(text("220").key("c_total").role("cell").column_index(2).column_span(2)),
                        ),
                ),
        )
    }

    let mut rt = Runtime::new((), table_view, (480.0, 240.0), Env::new(true, 1.0));
    rt.frame(0.0);

    let tree = rt.accessibility_tree();
    let by_key = |key: &str| {
        tree.nodes
            .iter()
            .find(|(_, n)| n.author_id() == Some(key))
            .map(|(_, n)| n)
            .unwrap_or_else(|| panic!("missing node {key}"))
    };

    let tbl = by_key("sales_table");
    assert_eq!(tbl.role(), Role::Table);
    assert_eq!((tbl.row_count(), tbl.column_count()), (Some(4), Some(3)));

    let ch_q1 = by_key("ch_q1");
    assert_eq!(ch_q1.role(), Role::ColumnHeader);
    assert_eq!((ch_q1.column_index(), ch_q1.column_span()), (Some(1), Some(2)));

    let rh_rev = by_key("rh_rev");
    assert_eq!(rh_rev.role(), Role::RowHeader);
    assert_eq!((rh_rev.column_index(), rh_rev.row_span()), (Some(0), Some(2)));

    let c_total = by_key("c_total");
    assert_eq!(c_total.role(), Role::Cell);
    assert_eq!((c_total.column_index(), c_total.column_span()), (Some(1), Some(2)));

    // Deliver the table tree through the Windows UIA adapter to verify clean ingestion.
    let hwnd: isize = 0x3003;
    let sample = |h: isize| NativeFocus::from_handles(h, h, h);
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    let activated = {
        let mut s = shared.state.lock().unwrap();
        let s = &mut *s;
        s.adapter.handle_wm_getobject(0, OBJID_CLIENT as isize, &mut s.activation)
    };
    assert!(activated.is_some());
    drop(activated);
    let initial = link.service(&mut rt, "Sales").expect("initial table tree");
    update_with(&shared, hwnd, initial, &sample, &mut |events| drop(events));
}

#[test]
fn rune_a11y_windows_raises_uia_notification_events() {
    let changes_rs =
        include_str!("../../../rune-a11y/src/windows/changes.rs").replace("\r\n", "\n");
    let util_rs =
        include_str!("../../../rune-a11y/src/windows/util.rs").replace("\r\n", "\n");

    for needle in [
        "UiaRaiseNotificationEvent",
        "NotificationKind_Other",
        "NotificationProcessing_ImportantMostRecent",
        "NotificationProcessing_All",
        "UIA_LiveRegionChangedEventId",
        "GetModuleHandleW",
        "GetProcAddress",
        "fn notification_processing_for_live(live: Live) -> Option<NotificationProcessing>",
        "fn notification_display_string(wide: &[u16]) -> Option<BStr>",
        "fn notification_activity_id(node_id: NodeId) -> BStr",
        "fn bstr_abi(value: &BStr) -> *mut core::ffi::c_void",
        "fn resolve_uia_raise_notification_event() -> Option<UiaRaiseNotificationEventFn>",
        "fn raise_notification_with(",
        "QueuedEvent::Notification {",
    ] {
        assert!(
            changes_rs.contains(needle),
            "crates/rune-a11y/src/windows/changes.rs must implement `{needle}`"
        );
    }

    for needle in [
        "pub(crate) fn as_slice(&self) -> &[u16]",
        "pub(crate) fn trim_notification_wide(wide: &[u16]) -> &[u16]",
        "Notification {",
        "display_string: BStr,",
        "activity_id: BStr,",
    ] {
        assert!(
            util_rs.contains(needle),
            "crates/rune-a11y/src/windows/util.rs must implement `{needle}`"
        );
    }
}

#[test]
fn rune_announce_and_live_region_updates_deliver_through_windows_adapter() {
    use rune_a11y::Live;
    use crate::a11y::tree::ANNOUNCER;
    use crate::{LiveRegion, Tx};

    struct StatusApp {
        status: String,
    }

    fn status_view(s: &StatusApp, _: &mut Cx<StatusApp>) -> El {
        col()
            .size(320.0, 160.0)
            .child(text(&s.status).key("status_bar").role("status"))
    }

    let mut rt = Runtime::new(
        StatusApp {
            status: "Idle".to_owned(),
        },
        status_view,
        (320.0, 160.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let hwnd: isize = 0x3004;
    let sample = |h: isize| NativeFocus::from_handles(h, h, h);
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    let activated = {
        let mut s = shared.state.lock().unwrap();
        let s = &mut *s;
        s.adapter
            .handle_wm_getobject(0, OBJID_CLIENT as isize, &mut s.activation)
    };
    assert!(activated.is_some());
    drop(activated);

    let initial = link.service(&mut rt, "StatusApp").expect("initial tree");
    update_with(&shared, hwnd, initial, &sample, &mut |events| drop(events));

    // Queue same-frame Assertive + Polite announcements; Assertive drains first, Polite second.
    assert!(!rt.update_if(|_, tx: &mut Tx| {
        tx.announce("Save failed", LiveRegion::Assertive);
        tx.announce("Draft synced", LiveRegion::Polite);
        false
    }));
    rt.frame(1.0 / 60.0);

    let u1 = link.service(&mut rt, "StatusApp").expect("assertive delta");
    let (_, ann1) = u1
        .nodes
        .iter()
        .find(|(id, _)| *id == ANNOUNCER)
        .expect("announcer in u1");
    assert_eq!(ann1.live(), Some(Live::Assertive));
    assert_eq!(ann1.label().map(|s| s.trim_end_matches('\u{200B}')), Some("Save failed"));
    let mut u1_raises = 0usize;
    update_with(&shared, hwnd, u1, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok());
        u1_raises += 1;
        drop(events);
    });
    assert_eq!(u1_raises, 1);

    let u2 = link.service(&mut rt, "StatusApp").expect("polite delta");
    let (_, ann2) = u2
        .nodes
        .iter()
        .find(|(id, _)| *id == ANNOUNCER)
        .expect("announcer in u2");
    assert_eq!(ann2.live(), Some(Live::Polite));
    assert_eq!(ann2.label().map(|s| s.trim_end_matches('\u{200B}')), Some("Draft synced"));
    let mut u2_raises = 0usize;
    update_with(&shared, hwnd, u2, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok());
        u2_raises += 1;
        drop(events);
    });
    assert_eq!(u2_raises, 1);

    // Repeat identical Polite text to exercise trailing ZWSP parity toggle + live region update.
    assert!(rt.update_if(|s: &mut StatusApp, tx: &mut Tx| {
        s.status = "Connected".to_owned();
        tx.announce("Draft synced", LiveRegion::Polite);
        true
    }));
    rt.frame(1.0 / 60.0);

    let u3 = link.service(&mut rt, "StatusApp").expect("repeat + live status delta");
    assert!(u3.nodes.iter().any(|(id, n)| {
        *id == ANNOUNCER
            && n.live() == Some(Live::Polite)
            && n.label().map(|l| l.trim_end_matches('\u{200B}')) == Some("Draft synced")
    }));
    assert!(u3.nodes.iter().any(|(_, n)| {
        n.author_id() == Some("status_bar")
            && n.live() == Some(Live::Polite)
            && n.label() == Some("Connected")
    }));
    let mut u3_raises = 0usize;
    update_with(&shared, hwnd, u3, &sample, &mut |events| {
        assert!(shared.state.try_lock().is_ok());
        u3_raises += 1;
        drop(events);
    });
    assert_eq!(u3_raises, 1);
}

#[test]
fn idle_probe_state_machine_arms_once_disarms_while_listening_and_rechecks_lazily() {
    let t0 = crate::time::now();
    let mut probe = IdleProbe::default();
    assert_eq!(probe, IdleProbe::Inactive);
    assert_eq!(probe.deadline(), None);
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: t0 }), Effects::none());

    // Untraversed root-only probe arms at PROBE_DEACTIVATE_GRACE (2 s); traversed AT arms at 10 s.
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::GetObject { now: t0, traversed: false }), Effects::none());
    assert_eq!(probe.deadline(), Some(t0 + PROBE_DEACTIVATE_GRACE));
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::GetObject { now: t0, traversed: true }), Effects::none());
    let due = t0 + IDLE_DEACTIVATE_GRACE;
    assert_eq!(probe, IdleProbe::Armed { due });
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: due - Duration::from_secs(1) }), Effects::none());
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: due }), Effects::one(IdleProbeEffect::ProbeNow));

    // Live UIA client still listening: disarms background timer (deadline == None) and rechecks lazily.
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::StillActive { now: due }), Effects::none());
    let next_check = due + IDLE_RECHECK_INTERVAL;
    assert_eq!(probe, IdleProbe::Listening { next_check });
    assert_eq!(probe.deadline(), None, "live screen reader must arm zero background timer wakes");
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: next_check - Duration::from_secs(1) }), Effects::none());
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Turn { now: next_check }), Effects::one(IdleProbeEffect::ProbeNow));

    // Deactivation returns to Inactive; later untraversed WM_GETOBJECT re-arms at +2 s cleanly.
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::Deactivated), Effects::none());
    assert_eq!(probe, IdleProbe::Inactive);
    let t2 = next_check + Duration::from_secs(5);
    assert_eq!(step_idle_probe(&mut probe, IdleProbeEvent::GetObject { now: t2, traversed: false }), Effects::none());
    assert_eq!(probe.deadline(), Some(t2 + PROBE_DEACTIVATE_GRACE));
}

#[test]
fn windows_idle_deactivation_distinguishes_minimized_and_root_probes_from_traversed_at() {
    let hwnd: isize = 0x5050;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));
    let t0 = crate::time::now();

    // 1. Minimized (IsIconic) WM_GETOBJECT while Inactive must leave adapter Inactive & A11yTree absent.
    assert!(handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || true, t0).is_none());
    assert!(!shared.state.lock().unwrap().adapter.is_active());
    assert_eq!(shared.state.lock().unwrap().idle_probe, IdleProbe::Inactive);
    assert!(link.service(&mut rt, "Form").is_none());
    assert!(rt.core().host.a11y_slot().is_none());

    // 2. Non-minimized bare root-only probe (!has_tree_traversed) arms at +2 s and deactivates at +2 s
    //    even with clients_listening = true (refcount == 1), dropping A11yTree.
    let res = handle_wm_getobject_with(&shared, 0, OBJID_CLIENT as isize, || false, t0);
    assert!(res.is_some());
    drop(res);
    let full = link.service(&mut rt, "Form").expect("initial tree");
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), Some(t0 + PROBE_DEACTIVATE_GRACE));
    assert!(!shared.state.lock().unwrap().adapter.has_tree_traversed());

    let t_probe = t0 + PROBE_DEACTIVATE_GRACE + Duration::from_millis(50);
    assert!(try_deactivate_idle_with(
        &shared, hwnd, t_probe,
        |a| a.try_deactivate_idle_at(t_probe, IDLE_DEACTIVATE_GRACE, true),
        &sample, drop,
    ));
    assert!(!shared.state.lock().unwrap().adapter.is_active());
    assert!(link.service(&mut rt, "Form").is_none());
    assert!(rt.core().host.a11y_slot().is_none());

    // 3. Traversed AT client (has_tree_traversed == true) keeps full 10 s grace + clients_listening
    //    protection across +15 s, then releases cleanly once no client listens.
    let _ = activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    let t1 = crate::time::now();
    {
        let mut s = shared.state.lock().unwrap();
        s.adapter.mark_tree_traversed_for_test();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now: t1, traversed: true });
    }
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), Some(t1 + IDLE_DEACTIVATE_GRACE));
    let before = t1 + Duration::from_secs(5);
    assert!(!try_deactivate_idle_with(&shared, hwnd, before, |a| a.try_deactivate_idle_at(before, IDLE_DEACTIVATE_GRACE, false), &sample, drop));
    let t_15s = t1 + Duration::from_secs(15);
    assert!(!try_deactivate_idle_with(&shared, hwnd, t_15s, |a| a.try_deactivate_idle_at(t_15s, IDLE_DEACTIVATE_GRACE, true), &sample, drop));
    assert!(shared.state.lock().unwrap().adapter.is_active());
    assert_eq!(shared.state.lock().unwrap().idle_probe.deadline(), None);

    let t2 = t_15s + IDLE_RECHECK_INTERVAL;
    let mut disconnected_unlocked = false;
    assert!(try_deactivate_idle_with(&shared, hwnd, t2, |a| {
        a.try_deactivate_idle_at(t2, IDLE_DEACTIVATE_GRACE, false).map(|disconnect| {
            let shared_ref = &shared;
            let flag = &mut disconnected_unlocked;
            move || {
                assert!(shared_ref.state.try_lock().is_ok(), "RefCell must unlock before disconnect");
                disconnect();
                *flag = true;
            }
        })
    }, &sample, drop));
    assert!(disconnected_unlocked && !shared.state.lock().unwrap().adapter.is_active());
    assert!(link.service(&mut rt, "Form").is_none() && rt.core().host.a11y_slot().is_none());

    // 4. Subsequent activation restores tree and host focus cleanly.
    let _ = activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    assert!(shared.state.lock().unwrap().adapter.is_active() && rt.core().host.a11y_slot().is_some());
    assert!(adapter_is_host_focused(&shared));
}

#[test]
fn reentrant_wm_getobject_during_disconnect_never_feeds_delta_to_placeholder() {
    let hwnd: isize = 0x5051;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let mut rt = form_rt();
    let (shared, mut link) = make_shared(hwnd, sample(hwnd));

    let _ = activate_tree(&shared, hwnd, &mut link, &mut rt, &sample);
    let t0 = crate::time::now();
    {
        let mut s = shared.state.lock().unwrap();
        let _ = step_idle_probe(&mut s.idle_probe, IdleProbeEvent::GetObject { now: t0, traversed: false });
        assert!(s.adapter.is_active() && !s.adapter.is_placeholder());
    }

    // Idle deactivation runs disconnect() with RefCell unlocked; simulate a nested WM_GETOBJECT
    // arriving during UiaDisconnectProvider that transitions Inactive -> Placeholder and upgrades
    // Inbox from Deactivate -> Reactivate.
    let t1 = t0 + IDLE_DEACTIVATE_GRACE + Duration::from_secs(1);
    let mut reentered = false;
    assert!(try_deactivate_idle_with(
        &shared,
        hwnd,
        t1,
        |a| {
            a.try_deactivate_idle_at(t1, IDLE_DEACTIVATE_GRACE, false).map(|disconnect| {
                let shared_ref = &shared;
                let flag = &mut reentered;
                move || {
                    disconnect();
                    let res = {
                        let mut s = shared_ref.state.lock().unwrap();
                        let s = &mut *s;
                        let r = s.adapter.handle_wm_getobject(
                            0,
                            OBJID_CLIENT as isize,
                            &mut s.activation,
                        );
                        if r.is_some() {
                            let _ = step_idle_probe(
                                &mut s.idle_probe,
                                IdleProbeEvent::GetObject { now: t1, traversed: false },
                            );
                        }
                        r
                    };
                    assert!(res.is_some());
                    drop(res);
                    *flag = true;
                }
            })
        },
        &sample,
        drop,
    ));
    assert!(reentered);
    assert!(shared.state.lock().unwrap().adapter.is_placeholder());

    // Before receive_core processes Asked::Reactivate, an unrelated frame produces no delta from
    // AccessibilityLink::update_paced, and even a direct delta (tree: None) passed to update_with
    // must not panic or transition the fresh Placeholder.
    rt.update(|s, _| s.presses += 1);
    rt.frame(1.0 / 60.0);
    let mut throttle = crate::a11y::throttle::State::default();
    assert!(
        link.update_paced(rt.core_mut(), &mut throttle, t1).is_none(),
        "pending Asked::Reactivate must suppress incremental delta emission",
    );
    let delta = rune_a11y::TreeUpdate {
        nodes: Vec::new(),
        tree: None,
        tree_id: TreeId::ROOT,
        focus: rune_a11y::NodeId(0),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, delta, &sample, &mut ignore);
    assert!(
        shared.state.lock().unwrap().adapter.is_placeholder(),
        "delta update must not corrupt a fresh Placeholder",
    );

    // Once receive_core runs via link.service, Asked::Reactivate rebuilds a full tree (tree: Some)
    // and transitions Placeholder -> Active cleanly.
    let full = link.service(&mut rt, "Form").expect("reactivation full tree");
    assert!(full.tree.is_some(), "reactivation must emit a full TreeInfo");
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    assert!(shared.state.lock().unwrap().adapter.is_active());
    assert!(!shared.state.lock().unwrap().adapter.is_placeholder());
    assert!(adapter_is_host_focused(&shared));
}

#[test]
fn rune_a11y_windows_preserves_idle_deactivation_and_shrink() {
    let adapter_rs =
        include_str!("../../../rune-a11y/src/windows/adapter.rs").replace("\r\n", "\n");
    let changes_rs =
        include_str!("../../../rune-a11y/src/windows/changes.rs").replace("\r\n", "\n");
    let context_rs =
        include_str!("../../../rune-a11y/src/windows/context.rs").replace("\r\n", "\n");

    for needle in [
        "try_deactivate_idle",
        "PROBE_DEACTIVATE_GRACE",
        "has_tree_traversed",
        "is_placeholder",
        "cached_platform_node_count",
    ] {
        assert!(
            adapter_rs.contains(needle),
            "crates/rune-a11y/src/windows/adapter.rs must implement `{needle}`",
        );
    }
    assert!(
        changes_rs.contains("is_bounds_or_transform_only")
            && changes_rs.contains("ChangeFlags::BOUNDS_OR_TRANSFORM"),
        "crates/rune-a11y/src/windows/changes.rs must consume ChangeFlags::BOUNDS_OR_TRANSFORM",
    );

    for needle in ["try_take_if_unreferenced", "SHRINK_MIN_CAP", "mark_tree_traversed"] {
        assert!(
            context_rs.contains(needle),
            "crates/rune-a11y/src/windows/context.rs must implement `{needle}`",
        );
    }
}

#[test]
fn notify_events_coalesces_structure_and_location_during_motion_and_flushes_once_on_settle() {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        EVENT_OBJECT_LOCATIONCHANGE, EVENT_OBJECT_REORDER,
    };

    let state = Cell::new(RootWinEventState::default());
    let mut fired = Vec::new();
    let changes = |structure, moved| crate::a11y::tree::Changes { structure, moved };
    let t0 = crate::time::now();

    // While motion is active, both structure (REORDER) and location changes coalesce cleanly.
    notify_events(changes(false, true), true, t0, &state, |e| fired.push(e));
    notify_events(changes(true, true), true, t0, &state, |e| fired.push(e));
    assert!(fired.is_empty(), "structure and moved ticks during motion must coalesce");
    assert!(state.get().pending_reorder && state.get().pending_moved);
    assert_eq!(state.get().flush_due, None);

    // Settling flushes one EVENT_OBJECT_REORDER and one EVENT_OBJECT_LOCATIONCHANGE.
    notify_events(changes(false, false), false, t0, &state, |e| fired.push(e));
    assert_eq!(fired, vec![EVENT_OBJECT_REORDER, EVENT_OBJECT_LOCATIONCHANGE]);
    assert!(!state.get().pending_reorder && !state.get().pending_moved);

    // A follow-up settled turn with no changes emits nothing.
    fired.clear();
    notify_events(changes(false, false), false, t0, &state, |e| fired.push(e));
    assert!(fired.is_empty());

    // After the rest debounce interval elapses, settling a subsequent motion emits once.
    let t1 = t0 + ROOT_WINEVENT_INTERVAL;
    notify_events(changes(false, true), true, t1, &state, |e| fired.push(e));
    assert!(fired.is_empty());
    notify_events(changes(false, true), false, t1, &state, |e| fired.push(e));
    assert_eq!(fired, vec![EVENT_OBJECT_LOCATIONCHANGE]);
    fired.clear();
    notify_events(changes(false, false), false, t1, &state, |e| fired.push(e));
    assert!(fired.is_empty(), "settled follow-up must not fire duplicate LOCATIONCHANGE");
}

#[test]
fn bounds_only_update_skips_platform_node_creation_while_property_changes_still_notify() {
    use rune_a11y::{Affine, Node, NodeId, Rect, Role, TreeInfo, TreeUpdate};

    let hwnd: isize = 0x5061;
    let sample = |h: isize| NativeFocus::from_handles(h, hwnd, hwnd);
    let (shared, _link) = make_shared(hwnd, sample(hwnd));

    let make_tree = |rect: Rect, label: &str, transform: Option<Affine>| {
        let mut root = Node::new(Role::Window);
        root.set_children(vec![NodeId(2)]);
        let mut btn = Node::new(Role::Button);
        btn.set_label(label);
        btn.set_bounds(rect);
        if let Some(t) = transform {
            btn.set_transform(t);
        }
        (root, btn)
    };

    // Activate via WM_GETOBJECT -> Placeholder, then deliver full tree.
    let res = {
        let mut s = shared.state.lock().unwrap();
        let s = &mut *s;
        s.adapter
            .handle_wm_getobject(0, OBJID_CLIENT as isize, &mut s.activation)
    };
    assert!(res.is_some());
    drop(res);

    let (root, btn) = make_tree(Rect::new(0.0, 0.0, 100.0, 30.0), "Go", None);
    let full = TreeUpdate {
        nodes: vec![(NodeId(1), root), (NodeId(2), btn)],
        tree: Some(TreeInfo::new(NodeId(1))),
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Full,
    };
    let mut ignore: fn(rune_a11y::windows::QueuedEvents) = drop;
    update_with(&shared, hwnd, full, &sample, &mut ignore);
    let count_after_init = shared.state.lock().unwrap().adapter.cached_platform_node_count();

    // Bounds-only and transform-only updates must not allocate a PlatformNode for NodeId(2).
    let (_, btn_moved) = make_tree(
        Rect::new(20.0, 40.0, 120.0, 70.0),
        "Go",
        Some(Affine::translate((5.0, 10.0))),
    );
    let bounds_delta = TreeUpdate {
        nodes: vec![(NodeId(2), btn_moved)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, bounds_delta, &sample, &mut ignore);
    assert_eq!(
        shared.state.lock().unwrap().adapter.cached_platform_node_count(),
        count_after_init,
        "bounds/transform-only update must skip COM PlatformNode creation",
    );

    // Changing a UIA property (label) takes the full path and creates the PlatformNode.
    let (_, btn_renamed) = make_tree(Rect::new(20.0, 40.0, 120.0, 70.0), "Stop", None);
    let label_delta = TreeUpdate {
        nodes: vec![(NodeId(2), btn_renamed)],
        tree: None,
        tree_id: TreeId::ROOT,
        focus: NodeId(1),
        kind: rune_a11y::UpdateKind::Incremental,
    };
    update_with(&shared, hwnd, label_delta, &sample, &mut ignore);
    assert!(
        shared.state.lock().unwrap().adapter.cached_platform_node_count() > count_after_init,
        "label change must still materialize PlatformNode and enqueue UIA property change",
    );
}

#[test]
fn logical_focus_override_governs_uia_host_focus_until_cleared() {
    let hwnd = 0x5501isize;
    let focused = Cell::new(false);
    let sample = |_: isize| NativeFocus { foreground: focused.get(), thread_focus: focused.get() };
    let (shared, _link) = make_shared(hwnd, sample(hwnd));
    let mut ignore = |_: rune_a11y::windows::QueuedEvents| {};
    assert!(!adapter_is_host_focused(&shared));

    // Ungrabbed shared popup: override to focused even while Win32 reports unfocused.
    super::set_focus_override_with(&shared, hwnd, Some(true), &sample, &mut ignore);
    assert!(adapter_is_host_focused(&shared));
    handle_focus_message(&shared, hwnd, WM_KILLFOCUS, 0, &sample, &mut ignore);
    assert!(adapter_is_host_focused(&shared));

    // Parent window yielding to a shared popup: override to unfocused even while Win32 is focused.
    focused.set(true);
    super::set_focus_override_with(&shared, hwnd, Some(false), &sample, &mut ignore);
    assert!(!adapter_is_host_focused(&shared));
    handle_focus_message(&shared, hwnd, WM_SETFOCUS, 0, &sample, &mut ignore);
    assert!(!adapter_is_host_focused(&shared));

    // Clearing the override restores the live Win32 focus reading immediately.
    super::set_focus_override_with(&shared, hwnd, None, &sample, &mut ignore);
    assert!(adapter_is_host_focused(&shared));
}

use super::*;

#[test]
fn classify_callback_validates_icon_id_and_routes_mouse_and_keyboard() {
    assert_eq!(
        classify_callback(1, 1, WIN32_WM_LBUTTONUP),
        Some(CallbackAction::Primary(MenuAnchor::Cursor))
    );
    assert_eq!(
        classify_callback(1, 1, WIN32_NIN_KEYSELECT),
        Some(CallbackAction::Primary(MenuAnchor::IconOrCursor))
    );
    assert_eq!(
        classify_callback(1, 1, WIN32_WM_RBUTTONUP),
        Some(CallbackAction::ContextMenu(MenuAnchor::Cursor))
    );
    assert_eq!(
        classify_callback(1, 1, WIN32_WM_CONTEXTMENU),
        Some(CallbackAction::ContextMenu(MenuAnchor::IconOrCursor))
    );

    // Mismatched icon id is rejected for every notification kind.
    for msg in [WIN32_WM_LBUTTONUP, WIN32_NIN_KEYSELECT, WIN32_WM_RBUTTONUP, WIN32_WM_CONTEXTMENU] {
        assert_eq!(classify_callback(0, 1, msg), None);
        assert_eq!(classify_callback(2, 1, msg), None);
        assert_eq!(classify_callback(usize::MAX, 1, msg), None);
    }

    // Unhandled messages and values with unexpected upper bits are ignored.
    assert_eq!(classify_callback(1, 1, 0x0200), None); // WM_MOUSEMOVE
    assert_eq!(classify_callback(1, 1, 0x0201), None); // WM_LBUTTONDOWN
    assert_eq!(classify_callback(1, 1, 0x0204), None); // WM_RBUTTONDOWN
    assert_eq!(classify_callback(1, 1, 0x0001_0000 | WIN32_WM_CONTEXTMENU), None);
}

#[test]
fn resolve_anchor_point_prefers_cursor_for_mouse_and_icon_center_for_keyboard() {
    let rect = Some([1720, 1040, 32, 40]);
    let cursor = Some([400, 300]);

    assert_eq!(resolve_anchor_point(MenuAnchor::Cursor, rect, cursor), [400, 300]);
    assert_eq!(resolve_anchor_point(MenuAnchor::Cursor, rect, None), [1736, 1060]);
    assert_eq!(resolve_anchor_point(MenuAnchor::Cursor, None, None), [0, 0]);

    assert_eq!(resolve_anchor_point(MenuAnchor::IconOrCursor, rect, cursor), [1736, 1060]);
    assert_eq!(resolve_anchor_point(MenuAnchor::IconOrCursor, None, cursor), [400, 300]);
    assert_eq!(resolve_anchor_point(MenuAnchor::IconOrCursor, None, None), [0, 0]);

    // Multi-monitor negative coordinates and saturating addition near i32::MAX.
    assert_eq!(
        resolve_anchor_point(MenuAnchor::IconOrCursor, Some([-200, -40, 32, 40]), None),
        [-184, -20]
    );
    assert_eq!(
        resolve_anchor_point(MenuAnchor::IconOrCursor, Some([i32::MAX - 2, 0, 20, 10]), None),
        [i32::MAX, 5]
    );
}

#[test]
fn picked_menu_item_id_maps_enabled_items_only() {
    let menu = vec![
        TrayItem::action("open", "Open"),
        TrayItem::action("disabled", "Disabled").enabled(false),
        TrayItem::Separator,
        TrayItem::check("sync", "Sync", true),
        TrayItem::check("locked", "Locked", false).enabled(false),
    ];

    assert_eq!(picked_menu_item_id(&menu, -1), None);
    assert_eq!(picked_menu_item_id(&menu, 0), None);
    assert_eq!(picked_menu_item_id(&menu, 1), Some("open".into()));
    assert_eq!(picked_menu_item_id(&menu, 2), None);
    assert_eq!(picked_menu_item_id(&menu, 3), None);
    assert_eq!(picked_menu_item_id(&menu, 4), Some("sync".into()));
    assert_eq!(picked_menu_item_id(&menu, 5), None);
    assert_eq!(picked_menu_item_id(&menu, 6), None);
}

#[test]
fn taskbar_created_and_icon_registration_lifecycle() {
    // Registration failure (0) must never match WM_NULL (0).
    assert!(!is_taskbar_created(0, 0));
    assert!(!is_taskbar_created(0xC042, 0));
    assert!(!retain_window_on_add_failure(0));

    let msg = 0xC042;
    assert!(is_taskbar_created(msg, msg));
    assert!(!is_taskbar_created(0, msg));
    assert!(!is_taskbar_created(msg + 1, msg));
    assert!(retain_window_on_add_failure(msg));

    // Startup outage: initial NIM_ADD fails -> Pending; live updates retry NIM_ADD until ready.
    let mut state = icon_state_after_add(false);
    assert_eq!(state, IconState::Pending);
    assert_eq!(update_op(state), UpdateOp::Add);
    state = icon_state_after_update(state, false);
    assert_eq!(state, IconState::Pending);

    // Update succeeds once Explorer is available -> Registered -> subsequent updates use NIM_MODIFY.
    state = icon_state_after_update(state, true);
    assert_eq!(state, IconState::Registered);
    assert_eq!(update_op(state), UpdateOp::Modify);

    // Transient NIM_MODIFY failure leaves Registered (TaskbarCreated will delete-then-add).
    state = icon_state_after_update(state, false);
    assert_eq!(state, IconState::Registered);

    // Failed TaskbarCreated re-add falls back to Pending so subsequent updates retry NIM_ADD.
    state = icon_state_after_add(false);
    assert_eq!(state, IconState::Pending);
    assert_eq!(update_op(state), UpdateOp::Add);
    state = icon_state_after_add(true);
    assert_eq!(state, IconState::Registered);
}

#[test]
fn menu_phase_normal_open_and_abort_paths() {
    let mut phase = MenuPhase::default();
    assert_eq!(phase, MenuPhase::Idle);

    // Empty menu or denied foreground aborts cleanly back to Idle.
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Start);
    assert_eq!(phase, MenuPhase::Preparing { anchor: MenuAnchor::Cursor });
    phase.abort_prepare();
    assert_eq!(phase, MenuPhase::Idle);

    // Re-entrant request during Preparing updates the anchor without emitting a second Start.
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Start);
    assert_eq!(phase.request_open(MenuAnchor::IconOrCursor), OpenAction::Coalesced);
    assert_eq!(phase.begin_tracking(), Some(MenuAnchor::IconOrCursor));
    assert_eq!(phase, MenuPhase::Tracking);

    // Normal tracking exit accepts command and returns to Idle.
    assert_eq!(phase.finish_tracking(), FinishAction::AcceptCommand);
    assert_eq!(phase, MenuPhase::Idle);
}

#[test]
fn menu_phase_reentrant_replacement_coalesces_discards_and_recovers_on_post_failure() {
    let mut phase = MenuPhase::Idle;
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Start);
    assert_eq!(phase.begin_tracking(), Some(MenuAnchor::Cursor));

    // First re-entrant open cancels active modal loop; a second while cancelling only updates anchor.
    assert_eq!(phase.request_open(MenuAnchor::IconOrCursor), OpenAction::CancelActive);
    assert_eq!(phase, MenuPhase::Cancelling { reopen: MenuAnchor::IconOrCursor });
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Coalesced);
    assert_eq!(phase, MenuPhase::Cancelling { reopen: MenuAnchor::Cursor });

    // Tracking finishes: raced command is discarded and reopen is queued.
    assert_eq!(phase.finish_tracking(), FinishAction::DiscardAndPostReopen);
    assert_eq!(phase, MenuPhase::ReopenPosted { anchor: MenuAnchor::Cursor });

    // A request arriving while REOPEN_MENU is queued updates the anchor without duplicate open.
    assert_eq!(phase.request_open(MenuAnchor::IconOrCursor), OpenAction::Coalesced);
    assert_eq!(phase.take_reopen(), Some(MenuAnchor::IconOrCursor));
    assert_eq!(phase, MenuPhase::Idle);

    // Stale REOPEN_MENU while Idle is ignored.
    assert_eq!(phase.take_reopen(), None);

    // Failed PostMessageW(REOPEN_MENU) resets to Idle so future opens are never wedged.
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Start);
    assert_eq!(phase.begin_tracking(), Some(MenuAnchor::Cursor));
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::CancelActive);
    assert_eq!(phase.finish_tracking(), FinishAction::DiscardAndPostReopen);
    phase.reopen_post_failed();
    assert_eq!(phase, MenuPhase::Idle);
}

#[test]
fn menu_phase_closing_and_unwind_reset_preserve_invariants() {
    // Closing during Preparing aborts begin_tracking and stays Closing on abort_prepare/unwind.
    let mut phase = MenuPhase::Idle;
    assert_eq!(phase.request_open(MenuAnchor::Cursor), OpenAction::Start);
    phase.mark_closing();
    assert_eq!(phase.request_open(MenuAnchor::IconOrCursor), OpenAction::Coalesced);
    phase.abort_prepare();
    assert_eq!(phase.begin_tracking(), None);
    phase.unwind_reset();
    assert_eq!(phase, MenuPhase::Closing);

    // Closing while Cancelling discards both command and deferred reopen.
    let mut phase = MenuPhase::Cancelling { reopen: MenuAnchor::Cursor };
    phase.mark_closing();
    assert_eq!(phase.finish_tracking(), FinishAction::Discard);
    assert_eq!(phase.take_reopen(), None);
    assert_eq!(phase, MenuPhase::Closing);

    // Unwind reset clears active in-flight phases but never wipes a queued reopen.
    let mut queued = MenuPhase::ReopenPosted { anchor: MenuAnchor::Cursor };
    queued.unwind_reset();
    assert_eq!(queued, MenuPhase::ReopenPosted { anchor: MenuAnchor::Cursor });

    for active in [
        MenuPhase::Preparing { anchor: MenuAnchor::Cursor },
        MenuPhase::Tracking,
        MenuPhase::Cancelling { reopen: MenuAnchor::IconOrCursor },
    ] {
        let mut p = active;
        p.unwind_reset();
        assert_eq!(p, MenuPhase::Idle);
    }
}

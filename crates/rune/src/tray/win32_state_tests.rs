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

    // Command ids are 1-based over Action/Check leaves (separators and submenus do not consume one).
    assert_eq!(picked_menu_item_id(&menu, -1), None);
    assert_eq!(picked_menu_item_id(&menu, 0), None);
    assert_eq!(picked_menu_item_id(&menu, 1), Some("open".into()));
    assert_eq!(picked_menu_item_id(&menu, 2), None); // disabled
    assert_eq!(picked_menu_item_id(&menu, 3), Some("sync".into()));
    assert_eq!(picked_menu_item_id(&menu, 4), None); // locked
    assert_eq!(picked_menu_item_id(&menu, 5), None);
}

#[test]
fn plan_win32_menu_builds_nested_submenus_shortcuts_and_depth_limit() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    let win_sc = |accel: &str| crate::Shortcut::parse_on(accel, crate::KeyPlatform::Windows).unwrap();
    let quit_sc = win_sc("mod+q");
    let pin_sc = win_sc("mod+shift+p");

    let menu = vec![
        TrayItem::submenu(
            "Recent & Files",
            vec![
                TrayItem::action("doc1", "Alpha.md"),
                TrayItem::Separator,
                TrayItem::submenu(
                    "More",
                    vec![TrayItem::check("pin", "Pin", true).key_equivalent(pin_sc.clone())],
                ),
            ],
        ),
        TrayItem::submenu("Empty", Vec::new()),
        TrayItem::submenu("Disabled", vec![TrayItem::action("hidden", "Hidden")]).enabled(false),
        TrayItem::action("quit", "Quit").key_equivalent(quit_sc.clone()),
    ];

    let plan = plan_win32_menu(&menu);
    assert_eq!(plan.entries.len(), 4);
    assert_eq!(plan.commands.len(), 4);
    assert_eq!(plan.lookup(0), None);
    assert_eq!(plan.lookup(1), Some("doc1".into()));
    assert_eq!(plan.lookup(2), Some("pin".into()));
    assert_eq!(plan.lookup(3), None); // inside disabled submenu
    assert_eq!(plan.lookup(4), Some("quit".into()));
    assert_eq!(plan.lookup(5), None);

    match &plan.entries[0] {
        Win32MenuEntry::Submenu { label, enabled: true, children } => {
            assert_eq!(label, "Recent && Files");
            assert_eq!(children.len(), 3);
            assert_eq!(children[1], Win32MenuEntry::Separator);
            match &children[2] {
                Win32MenuEntry::Submenu { label, enabled: true, children: inner } => {
                    assert_eq!(label, "More");
                    assert_eq!(
                        inner,
                        &vec![Win32MenuEntry::Action {
                            command_id: 2,
                            label: format!("Pin\t{}", pin_sc.menu_keycaps().join("+")),
                            enabled: true,
                            checked: Some(true),
                        }]
                    );
                }
                other => panic!("expected nested submenu, got {other:?}"),
            }
        }
        other => panic!("expected top submenu, got {other:?}"),
    }

    assert_eq!(
        plan.entries[1],
        Win32MenuEntry::Submenu { label: "Empty".into(), enabled: true, children: Vec::new() }
    );
    assert_eq!(
        plan.entries[2],
        Win32MenuEntry::Submenu {
            label: "Disabled".into(),
            enabled: false,
            children: vec![Win32MenuEntry::Action {
                command_id: 3,
                label: "Hidden".into(),
                enabled: false,
                checked: None,
            }],
        }
    );

    if !cfg!(target_os = "macos") {
        assert_eq!(
            plan.entries[3],
            Win32MenuEntry::Action {
                command_id: 4,
                label: "Quit\tCtrl+Q".into(),
                enabled: true,
                checked: None,
            }
        );
    }

    // Depth truncation: submenu at depth MAX_SUBMENU_DEPTH is empty and allocates no leaf ids.
    let mut deep = TrayItem::action("too_deep", "Too Deep");
    for level in (0..(super::MAX_SUBMENU_DEPTH + 4)).rev() {
        deep = TrayItem::submenu(format!("L{level}"), vec![deep]);
    }
    let deep_plan = plan_win32_menu(&[deep]);
    assert!(deep_plan.commands.is_empty());
    let mut cursor = deep_plan.entries.as_slice();
    let mut levels = 0usize;
    while let [Win32MenuEntry::Submenu { children, .. }] = cursor {
        levels += 1;
        cursor = children.as_slice();
    }
    assert_eq!(levels, super::MAX_SUBMENU_DEPTH + 1);
    assert!(cursor.is_empty());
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

#[test]
fn system_uses_light_theme_decodes_dark_default_and_light() {
    assert!(system_uses_light_theme_is_dark(None));
    assert!(system_uses_light_theme_is_dark(Some(0)));
    assert!(!system_uses_light_theme_is_dark(Some(1)));
    assert!(!system_uses_light_theme_is_dark(Some(u32::MAX)));
}

#[test]
fn template_tint_rgb_and_theme_transition_plan() {
    assert_eq!(template_tint_rgb(true, true), Some(0xff));
    assert_eq!(template_tint_rgb(true, false), Some(0x00));
    assert_eq!(template_tint_rgb(false, true), None);
    assert_eq!(template_tint_rgb(false, false), None);

    assert_eq!(
        plan_theme_transition(true, Some(true), true, true),
        ThemeTransition {
            changed: false,
            rebuild_icon: false,
        }
    );
    assert_eq!(
        plan_theme_transition(true, Some(true), false, true),
        ThemeTransition {
            changed: true,
            rebuild_icon: true,
        }
    );
    assert_eq!(
        plan_theme_transition(false, None, true, false),
        ThemeTransition {
            changed: true,
            rebuild_icon: false,
        }
    );
    assert_eq!(
        plan_theme_transition(true, None, true, false),
        ThemeTransition {
            changed: false,
            rebuild_icon: false,
        }
    );
}

#[test]
fn failed_template_retint_retries_without_reemitting_theme_changed() {
    let mut reported = true;
    let mut applied = Some(true);

    // 1. Dark -> light: icon creation fails. Reported theme advances and emits once, while
    //    `applied` stays stale at `Some(true)`.
    let tr = plan_theme_transition(reported, applied, false, true);
    reported = false;
    assert_eq!(
        tr,
        ThemeTransition {
            changed: true,
            rebuild_icon: true,
        }
    );
    applied = applied_dark_after_rebuild(applied, false, false, false);
    assert_eq!(applied, Some(true));

    // 2. Same-theme retry: icon creation succeeds, but `Shell_NotifyIconW` fails. Must retry
    //    without re-emitting `ThemeChanged`, and clear `applied` to `None` because the slot swapped
    //    without a confirmed shell update.
    let tr = plan_theme_transition(reported, applied, false, true);
    assert_eq!(
        tr,
        ThemeTransition {
            changed: false,
            rebuild_icon: true,
        }
    );
    applied = applied_dark_after_rebuild(applied, false, true, false);
    assert_eq!(applied, None);

    // Even a reverse-theme transition retries when `applied` is `None`.
    assert_eq!(
        plan_theme_transition(false, applied, true, true),
        ThemeTransition {
            changed: true,
            rebuild_icon: true,
        }
    );

    // 3. Same-theme retry succeeds: `applied` advances to `Some(false)`, no `ThemeChanged`.
    let tr = plan_theme_transition(reported, applied, false, true);
    assert_eq!(
        tr,
        ThemeTransition {
            changed: false,
            rebuild_icon: true,
        }
    );
    applied = applied_dark_after_rebuild(applied, false, true, true);
    assert_eq!(applied, Some(false));

    // 4. Subsequent same-theme refresh is a no-op once applied.
    assert_eq!(
        plan_theme_transition(reported, applied, false, true),
        ThemeTransition {
            changed: false,
            rebuild_icon: false,
        }
    );

    // 5. `TaskbarCreated` transitions: failure clears `applied`; success records rebuilt tint or
    //    preserves `prev_applied` when creation failed; non-template clears `applied`.
    assert_eq!(
        applied_dark_after_taskbar_created(Some(true), false, true, true, true, false),
        None
    );
    assert_eq!(
        applied_dark_after_taskbar_created(Some(true), false, true, true, false, true),
        Some(true)
    );
    assert_eq!(
        applied_dark_after_taskbar_created(Some(true), false, true, true, true, true),
        Some(false)
    );
    assert_eq!(
        applied_dark_after_taskbar_created(Some(false), false, true, false, false, true),
        Some(false)
    );
    assert_eq!(
        applied_dark_after_taskbar_created(Some(false), false, false, false, false, true),
        None
    );
}

#[test]
fn should_refresh_theme_area_matches_immersive_color_set_and_null() {
    let utf16 = |s: &str| s.encode_utf16().collect::<Vec<u16>>();
    assert!(should_refresh_theme_area(None));
    assert!(should_refresh_theme_area(Some(&utf16("ImmersiveColorSet"))));
    assert!(should_refresh_theme_area(Some(&utf16("immersivecolorset"))));
    assert!(should_refresh_theme_area(Some(&utf16("IMMERSIVECOLORSET"))));
    for other in ["", "Intl", "Environment", "Policy", "ImmersiveColorSe", "ImmersiveColorSet2"] {
        assert!(!should_refresh_theme_area(Some(&utf16(other))), "{other:?} must not match");
    }
    let non_ascii = [0x0149u16; 17];
    assert!(!should_refresh_theme_area(Some(&non_ascii)));
}

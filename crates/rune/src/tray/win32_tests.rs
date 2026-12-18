use super::*;
use crate::tray::win32_state::{
    WIN32_NIN_KEYSELECT, WIN32_WM_CONTEXTMENU, WIN32_WM_LBUTTONUP, WIN32_WM_RBUTTONUP,
};
use std::cell::RefCell;

fn test_context(
    menu: Vec<TrayItem>,
    menu_on_primary_click: bool,
    on_event: impl Fn(TrayEvent) + Send + Sync + 'static,
) -> Context {
    Context {
        model: Arc::new(Mutex::new(Model {
            tooltip: String::new(),
            accessibility_label: String::new(),
            menu,
            menu_on_primary_click,
            pending_icon: None,
            registered: false,
        })),
        on_event: Arc::new(on_event),
        icon: Cell::new(ptr::null_mut()),
        taskbar_created: 0xC042,
        icon_state: Cell::new(IconState::Pending),
        menu_phase: Cell::new(MenuPhase::Idle),
        template_icon: RefCell::new(None),
        taskbar_dark: Cell::new(true),
        applied_dark: Cell::new(None),
    }
}

#[test]
fn win32_state_constants_match_windows_sys() {
    assert_eq!(WIN32_WM_CONTEXTMENU, WM_CONTEXTMENU);
    assert_eq!(WIN32_WM_LBUTTONUP, WM_LBUTTONUP);
    assert_eq!(WIN32_WM_RBUTTONUP, WM_RBUTTONUP);
    assert_eq!(WIN32_NIN_KEYSELECT, NIN_SELECT | NINF_KEY);
}

#[test]
fn create_window_is_hidden_unparented_top_level_tool_popup() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cb_events = events.clone();
    let mut context = Box::new(test_context(Vec::new(), false, move |ev| {
        cb_events.lock().unwrap().push(ev);
    }));
    let hwnd = create_window(&mut context).expect("create hidden top-level tray window");
    // SAFETY: `hwnd` is a live window owned by this thread until `DestroyWindow` below.
    unsafe {
        assert_eq!(IsWindowVisible(hwnd), 0, "tray window must remain hidden");
        assert!(GetParent(hwnd).is_null(), "tray window must be unparented");
        assert_eq!(
            GetAncestor(hwnd, GA_PARENT),
            GetDesktopWindow(),
            "tray window must be top-level (not HWND_MESSAGE) so TaskbarCreated broadcasts arrive"
        );
        let style = GetWindowLongW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongW(hwnd, GWL_EXSTYLE) as u32;
        assert_ne!(style & WS_POPUP, 0, "tray window must have WS_POPUP");
        assert_ne!(ex_style & WS_EX_TOOLWINDOW, 0, "tray window must have WS_EX_TOOLWINDOW");
        assert_eq!(
            ex_style & WS_EX_NOACTIVATE,
            0,
            "tray window must allow SetForegroundWindow for TrackPopupMenu dismissal"
        );

        // Wrong icon id is ignored.
        SendMessageW(hwnd, CALLBACK, (ICON_ID + 1) as WPARAM, WM_LBUTTONUP as LPARAM);
        SendMessageW(hwnd, CALLBACK, (ICON_ID + 1) as WPARAM, WM_CONTEXTMENU as LPARAM);
        assert!(events.lock().unwrap().is_empty());

        // Left-click and keyboard NIN_KEYSELECT activate when menu_on_primary_click is false.
        SendMessageW(hwnd, CALLBACK, ICON_ID as WPARAM, WM_LBUTTONUP as LPARAM);
        SendMessageW(hwnd, CALLBACK, ICON_ID as WPARAM, WIN32_NIN_KEYSELECT as LPARAM);

        // Keyboard WM_CONTEXTMENU emits MenuOpened (empty menu returns without TrackPopupMenu).
        SendMessageW(hwnd, CALLBACK, ICON_ID as WPARAM, WM_CONTEXTMENU as LPARAM);

        assert_eq!(
            *events.lock().unwrap(),
            vec![
                TrayEvent::Activate { token: None },
                TrayEvent::Activate { token: None },
                TrayEvent::MenuOpened,
            ]
        );

        DestroyWindow(hwnd);
        // Drain WM_QUIT posted by WM_DESTROY so other tests on this thread see a clean queue.
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&mut msg, ptr::null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE);
    }
    assert_eq!(context.menu_phase.get(), MenuPhase::Closing);
    assert_eq!(context.icon_state.get(), IconState::Pending);
}

#[test]
fn nin_keyselect_opens_menu_when_menu_on_primary_click_enabled() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cb_events = events.clone();
    let model = Arc::new(Mutex::new(Model {
        tooltip: String::new(),
        accessibility_label: String::new(),
        menu: vec![TrayItem::action("open", "Open")],
        menu_on_primary_click: true,
        pending_icon: None,
        registered: false,
    }));
    let cb_model = model.clone();
    let mut context = Box::new(Context {
        model,
        on_event: Arc::new(move |ev| {
            cb_events.lock().unwrap().push(ev.clone());
            // Clear menu inside MenuOpened so TrackPopupMenu does not block the test thread.
            if ev == TrayEvent::MenuOpened {
                cb_model.lock().unwrap().menu.clear();
            }
        }),
        icon: Cell::new(ptr::null_mut()),
        taskbar_created: 0,
        icon_state: Cell::new(IconState::Pending),
        menu_phase: Cell::new(MenuPhase::Idle),
        template_icon: RefCell::new(None),
        taskbar_dark: Cell::new(true),
        applied_dark: Cell::new(None),
    });

    let hwnd = create_window(&mut context).expect("create window");
    // SAFETY: `hwnd` is owned by this thread until `DestroyWindow` below.
    unsafe {
        // WM_NULL must not match taskbar_created == 0.
        SendMessageW(hwnd, WM_NULL, 0, 0);
        SendMessageW(hwnd, CALLBACK, ICON_ID as WPARAM, WIN32_NIN_KEYSELECT as LPARAM);
        DestroyWindow(hwnd);
        let mut msg: MSG = std::mem::zeroed();
        PeekMessageW(&mut msg, ptr::null_mut(), WM_QUIT, WM_QUIT, PM_REMOVE);
    }
    assert_eq!(*events.lock().unwrap(), vec![TrayEvent::MenuOpened]);
}

#[test]
fn taskbar_created_deletes_before_adding_and_update_preserves_pending_icon() {
    let first = 0x1111usize as HICON;
    let second = 0x2222usize as HICON;
    let context = test_context(Vec::new(), false, |_| {});
    context.icon.set(first);
    context.icon_state.set(IconState::Pending);

    // Queue a replacement icon while Explorer is still unavailable.
    context.model.lock().unwrap().pending_icon =
        Some(TrayIcon::rgba(1, 1, vec![255, 0, 0, 255]));
    let mut ops = Vec::new();
    let mut destroyed = Vec::new();
    handle_update(
        &context,
        |_| second,
        |msg| {
            ops.push((msg, context.icon.get()));
            false
        },
        |old| destroyed.push(old),
    );
    assert_eq!(ops, vec![(NIM_ADD, second)]);
    assert_eq!(destroyed, vec![first]);
    assert_eq!(context.icon.get(), second);
    assert_eq!(context.icon_state.get(), IconState::Pending);

    // TaskbarCreated must delete before adding and register the swapped icon handle.
    let sequence = RefCell::new(Vec::new());
    handle_taskbar_created(
        &context,
        || sequence.borrow_mut().push((NIM_DELETE, context.icon.get())),
        || {
            sequence.borrow_mut().push((NIM_ADD, context.icon.get()));
            true
        },
    );
    assert_eq!(sequence.into_inner(), vec![(NIM_DELETE, second), (NIM_ADD, second)]);
    assert_eq!(context.icon_state.get(), IconState::Registered);

    // Subsequent updates use NIM_MODIFY once registered.
    let mut update_msgs = Vec::new();
    handle_update(
        &context,
        |_| ptr::null_mut(),
        |msg| {
            update_msgs.push(msg);
            true
        },
        |_| panic!("no icon replaced"),
    );
    assert_eq!(update_msgs, vec![NIM_MODIFY]);
    assert_eq!(context.icon_state.get(), IconState::Registered);
}

#[test]
fn cancel_active_menu_falls_back_to_cancel_mode_only_when_end_menu_fails() {
    let log = RefCell::new(Vec::new());
    cancel_active_menu_with(
        || {
            log.borrow_mut().push("end_menu_ok");
            true
        },
        || log.borrow_mut().push("cancel_mode"),
    );
    assert_eq!(*log.borrow(), vec!["end_menu_ok"]);

    log.borrow_mut().clear();
    cancel_active_menu_with(
        || {
            log.borrow_mut().push("end_menu_fail");
            false
        },
        || log.borrow_mut().push("cancel_mode"),
    );
    assert_eq!(log.into_inner(), vec!["end_menu_fail", "cancel_mode"]);
}

#[test]
fn create_swap_and_destroy_icon_handles_valid_and_zero_dimensions() {
    // Zero dimensions return null without calling CreateIcon.
    assert!(create_icon(&TrayIcon::rgba(0, 0, Vec::new())).is_null());
    assert!(create_icon(&TrayIcon::rgba(0, 16, Vec::new())).is_null());
    assert!(create_icon(&TrayIcon::rgba(16, 0, Vec::new())).is_null());
    assert!(create_icon(&TrayIcon::rgba(16, 16, vec![255; 15])).is_null());

    // One pixel wide: each AND-mask row is a whole WORD, which `CreateIcon` reads in full.
    let narrow = create_icon(&TrayIcon::rgba(1, 16, [0, 0, 0, 0, 255, 255, 255, 255].repeat(8)));
    assert!(!narrow.is_null());
    // SAFETY: `narrow` was created by `create_icon` and is owned by this test.
    unsafe { assert_ne!(DestroyIcon(narrow), 0) };

    // Creating, swapping, and destroying offscreen HICONs opens no window or taskbar item.
    let first = create_icon(&TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]));
    assert!(!first.is_null());
    let slot = Cell::new(first);

    // Null replacement keeps the existing handle.
    assert!(swap_icon(&slot, ptr::null_mut()).is_none());
    assert_eq!(slot.get(), first);

    let second = create_icon(&TrayIcon::rgba(16, 16, vec![255, 64, 64, 255].repeat(16 * 16)));
    assert!(!second.is_null());
    let old = swap_icon(&slot, second);
    assert_eq!(old, Some(first));
    assert_eq!(slot.get(), second);

    // SAFETY: Both HICONs were created by `create_icon` and are owned exclusively by this test.
    unsafe {
        assert_ne!(DestroyIcon(first), 0);
        assert_ne!(DestroyIcon(second), 0);
    }
}

#[test]
fn create_icon_for_size_handles_multi_scale_and_rejects_invalid_variants() {
    let multi = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4])
        .with_rgba(32, 32, vec![128; 32 * 32 * 4]);
    let small = create_icon_for_size(&multi, 16, 16);
    let large = create_icon_for_size(&multi, 32, 32);
    assert!(!small.is_null());
    assert!(!large.is_null());
    // SAFETY: Both HICONs were created by `create_icon_for_size` and are owned by this test.
    unsafe {
        assert_ne!(DestroyIcon(small), 0);
        assert_ne!(DestroyIcon(large), 0);
    }

    let bad_zero = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).with_rgba(0, 32, Vec::new());
    assert!(create_icon_for_size(&bad_zero, 16, 16).is_null());

    let bad_len = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).with_rgba(32, 32, vec![0; 8]);
    assert!(create_icon_for_size(&bad_len, 16, 16).is_null());

    let bad_pt = TrayIcon::rgba(16, 16, vec![255; 16 * 16 * 4]).point_size(0.0, 16.0);
    assert!(create_icon_for_size(&bad_pt, 16, 16).is_null());
}

#[test]
fn icon_identifier_and_rect_conversion_match_win32_layout() {
    let fake_hwnd = 0x1234usize as HWND;
    let id = icon_identifier(fake_hwnd);
    assert_eq!(id.cbSize, size_of::<NOTIFYICONIDENTIFIER>() as u32);
    assert_eq!(id.hWnd, fake_hwnd);
    assert_eq!(id.uID, ICON_ID);

    assert_eq!(
        rect_to_xywh(RECT { left: 1720, top: 1040, right: 1752, bottom: 1080 }),
        Some([1720, 1040, 32, 40])
    );
    assert_eq!(
        rect_to_xywh(RECT { left: -200, top: -40, right: -168, bottom: 0 }),
        Some([-200, -40, 32, 40])
    );
    assert_eq!(rect_to_xywh(RECT { left: 10, top: 10, right: 10, bottom: 30 }), None);
    assert_eq!(rect_to_xywh(RECT { left: 30, top: 10, right: 10, bottom: 30 }), None);
    assert_eq!(rect_to_xywh(RECT { left: i32::MIN, top: 0, right: 10, bottom: 10 }), None);
}

#[test]
fn menu_item_flags_set_checked_unchecked_and_grayed() {
    assert_eq!(menu_item_flags(true, None), MF_STRING);
    assert_eq!(menu_item_flags(false, None), MF_STRING | MF_GRAYED);
    assert_eq!(menu_item_flags(true, Some(true)), MF_STRING | MF_CHECKED);
    assert_eq!(menu_item_flags(true, Some(false)), MF_STRING | MF_UNCHECKED);
    assert_eq!(menu_item_flags(false, Some(true)), MF_STRING | MF_GRAYED | MF_CHECKED);
    assert_eq!(menu_item_flags(false, Some(false)), MF_STRING | MF_GRAYED | MF_UNCHECKED);
}

#[test]
fn set_tip_uses_accessibility_label_when_tooltip_is_empty() {
    let decode_tip = |d: &NOTIFYICONDATAW| {
        let len = d.szTip.iter().position(|&c| c == 0).unwrap_or(d.szTip.len());
        String::from_utf16(&d.szTip[..len]).unwrap()
    };

    let mut d = data(ptr::null_mut(), NIF_TIP);
    set_tip(&mut d, super::super::win32_resolved_tip("", "Agent unavailable"));
    assert_eq!(decode_tip(&d), "Agent unavailable");

    let mut d = data(ptr::null_mut(), NIF_TIP);
    set_tip(&mut d, super::super::win32_resolved_tip("Visible tip", "Agent unavailable"));
    assert_eq!(decode_tip(&d), "Visible tip");

    let mut d = data(ptr::null_mut(), NIF_TIP);
    set_tip(&mut d, super::super::win32_resolved_tip("", ""));
    assert_eq!(decode_tip(&d), "");
}

#[test]
fn menu_opened_refreshes_items_before_foreground_admission_and_skips_empty_or_denied() {
    let model = Arc::new(Mutex::new(Model {
        tooltip: String::new(),
        accessibility_label: String::new(),
        menu: Vec::new(),
        menu_on_primary_click: false,
        pending_icon: None,
        registered: true,
    }));
    let events = Arc::new(Mutex::new(Vec::new()));
    let phase = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cb_model = model.clone();
    let cb_events = events.clone();
    let cb_phase = phase.clone();
    let context = Context {
        model,
        on_event: Arc::new(move |ev| {
            cb_events.lock().unwrap().push(ev.clone());
            if ev == TrayEvent::MenuOpened {
                let step = cb_phase.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
                let next = match step {
                    0 => vec![TrayItem::action("fresh", "Fresh")],
                    1 => vec![TrayItem::check("sync", "Synced", true)],
                    2 => vec![TrayItem::action("denied", "Denied")],
                    _ => Vec::new(),
                };
                cb_model.lock().unwrap().menu = next;
            }
        }),
        icon: Cell::new(ptr::null_mut()),
        taskbar_created: 0xC042,
        icon_state: Cell::new(IconState::Registered),
        menu_phase: Cell::new(MenuPhase::Idle),
        template_icon: RefCell::new(None),
        taskbar_dark: Cell::new(true),
        applied_dark: Cell::new(None),
    };

    // Starts empty, populated lazily during MenuOpened.
    let shown = run_menu_request(
        &context,
        MenuAnchor::Cursor,
        || panic!("not tracking"),
        || true,
        |items, anchor| Some((items.to_vec(), anchor)),
        || panic!("no reopen"),
    );
    assert_eq!(shown, Some((vec![TrayItem::action("fresh", "Fresh")], MenuAnchor::Cursor)));

    // Replaces stale items synchronously during MenuOpened.
    let shown = run_menu_request(
        &context,
        MenuAnchor::IconOrCursor,
        || panic!("not tracking"),
        || true,
        |items, anchor| Some((items.to_vec(), anchor)),
        || panic!("no reopen"),
    );
    assert_eq!(
        shown,
        Some((vec![TrayItem::check("sync", "Synced", true)], MenuAnchor::IconOrCursor))
    );

    // Denied foreground still emitted MenuOpened (lazy refresh ran), skips tracking cleanly.
    let mut tracked_when_denied = false;
    let shown = run_menu_request(
        &context,
        MenuAnchor::Cursor,
        || panic!("not tracking"),
        || false,
        |_, _| {
            tracked_when_denied = true;
            Some("denied".to_string())
        },
        || panic!("no reopen"),
    );
    assert_eq!(shown, None);
    assert!(!tracked_when_denied);
    assert_eq!(
        context.model.lock().unwrap().menu,
        vec![TrayItem::action("denied", "Denied")]
    );

    // Clearing the menu during MenuOpened skips both foreground request and tracking.
    let mut checked_foreground = false;
    let shown = run_menu_request(
        &context,
        MenuAnchor::Cursor,
        || panic!("not tracking"),
        || {
            checked_foreground = true;
            true
        },
        |_, _| Some(()),
        || panic!("no reopen"),
    );
    assert_eq!(shown, None);
    assert!(!checked_foreground);

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::MenuOpened,
            TrayEvent::MenuOpened,
            TrayEvent::MenuOpened,
            TrayEvent::MenuOpened,
        ]
    );
    assert_eq!(context.menu_phase.get(), MenuPhase::Idle);
}

#[test]
fn reentrant_menu_request_cancels_discards_command_and_posts_reopen_after_wm_null() {
    let calls = Arc::new(std::sync::atomic::AtomicUsize::new(0));
    let cb_calls = calls.clone();
    let context = test_context(vec![TrayItem::action("open", "Open")], false, move |_| {
        cb_calls.fetch_add(1, std::sync::atomic::Ordering::SeqCst);
        // Verify panicking MenuOpened is caught without blocking tracking or leaving state stuck.
        panic!("boom");
    });

    let trace = RefCell::new(Vec::new());
    let picked = run_menu_request(
        &context,
        MenuAnchor::Cursor,
        || panic!("outer is not tracking yet"),
        || true,
        |items, _| {
            trace.borrow_mut().push("track_start");
            // Nested menu request arrives while TrackPopupMenu is active.
            let nested: Option<String> = run_menu_request(
                &context,
                MenuAnchor::IconOrCursor,
                || trace.borrow_mut().push("cancel_active"),
                || panic!("nested must not request foreground"),
                |_, _| panic!("nested must not re-enter TrackPopupMenu"),
                || panic!("nested must not post reopen"),
            );
            assert_eq!(nested, None);
            // Simulate WM_NULL posted immediately after TrackPopupMenu returns.
            trace.borrow_mut().push("post_wm_null");
            // Simulate a raced non-zero command id returned right as cancel hit.
            picked_menu_item_id(items, 1)
        },
        || {
            trace.borrow_mut().push("post_reopen");
            true
        },
    );

    // Raced command was discarded and reopen was posted strictly after WM_NULL.
    assert_eq!(picked, None);
    assert_eq!(
        *trace.borrow(),
        vec!["track_start", "cancel_active", "post_wm_null", "post_reopen"]
    );
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 1);
    assert_eq!(
        context.menu_phase.get(),
        MenuPhase::ReopenPosted { anchor: MenuAnchor::IconOrCursor }
    );

    // Dispatching the deferred reopen emits a fresh MenuOpened with the latest anchor.
    let mut phase = context.menu_phase.get();
    let reopen_anchor = phase.take_reopen().expect("queued reopen");
    context.menu_phase.set(phase);
    let reopened = run_menu_request(
        &context,
        reopen_anchor,
        || panic!("not tracking"),
        || true,
        |items, anchor| Some((picked_menu_item_id(items, 1), anchor)),
        || panic!("no second reopen"),
    );
    assert_eq!(reopened, Some((Some("open".into()), MenuAnchor::IconOrCursor)));
    assert_eq!(calls.load(std::sync::atomic::Ordering::SeqCst), 2);
    assert_eq!(context.menu_phase.get(), MenuPhase::Idle);
}

#[test]
fn host_shown_tracks_icon_state_transitions_and_deduplicates_events() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cb_events = events.clone();
    let context = test_context(Vec::new(), false, move |ev| {
        cb_events.lock().unwrap().push(ev);
    });
    assert!(!context.model.lock().unwrap().registered);

    // Failed update while Pending emits nothing.
    handle_update(&context, |_| ptr::null_mut(), |_| false, |_| {});
    assert!(!context.model.lock().unwrap().registered);
    assert!(events.lock().unwrap().is_empty());

    // TaskbarCreated succeeds: Pending -> Registered emits HostChanged(true).
    handle_taskbar_created(&context, || {}, || true);
    assert!(context.model.lock().unwrap().registered);

    // Subsequent update/re-add that stays Registered emits nothing.
    handle_update(&context, |_| ptr::null_mut(), |_| true, |_| {});
    handle_taskbar_created(&context, || {}, || true);
    assert!(context.model.lock().unwrap().registered);

    // TaskbarCreated fails: Registered -> Pending emits HostChanged(false).
    handle_taskbar_created(&context, || {}, || false);
    assert!(!context.model.lock().unwrap().registered);

    // Later update recovers: Pending -> Registered emits HostChanged(true).
    handle_update(&context, |_| ptr::null_mut(), |_| true, |_| {});
    assert!(context.model.lock().unwrap().registered);

    // Teardown clears registered without emitting HostChanged(false).
    set_icon_state(&context, IconState::Pending, false);
    assert!(!context.model.lock().unwrap().registered);

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::HostChanged(true),
            TrayEvent::HostChanged(false),
            TrayEvent::HostChanged(true),
        ]
    );
}

#[test]
fn build_popup_menu_constructs_nested_submenus_shortcuts_and_depth_bound() {
    let _guard = crate::labels::test_lock();
    crate::set_labels(|_| None);

    fn read_label(menu: HMENU, pos: u32) -> String {
        let mut buf = [0u16; 128];
        // SAFETY: `menu` is a live Win32 HMENU created in this test.
        let len = unsafe { GetMenuStringW(menu, pos, buf.as_mut_ptr(), buf.len() as i32, MF_BYPOSITION) };
        String::from_utf16_lossy(&buf[..len as usize])
    }

    let quit_sc: crate::Shortcut = "mod+q".parse().unwrap();
    let pin_sc: crate::Shortcut = "mod+shift+p".parse().unwrap();
    let items = vec![
        TrayItem::submenu(
            "Recent & Files",
            vec![
                TrayItem::action("doc1", "Alpha.md"),
                TrayItem::Separator,
                TrayItem::check("pin", "Pin", true).key_equivalent(pin_sc),
            ],
        ),
        TrayItem::submenu("Empty", Vec::new()),
        TrayItem::submenu("Locked", vec![TrayItem::action("secret", "Secret")]).enabled(false),
        TrayItem::action("quit", "Quit").key_equivalent(quit_sc),
    ];

    let plan = plan_win32_menu(&items);
    let popup = build_popup_menu(&plan.entries).expect("create popup menu");

    // SAFETY: `popup.0` and its child submenus are live on this thread until `popup` drops.
    unsafe {
        assert_eq!(GetMenuItemCount(popup.0), 4);
        assert_eq!(read_label(popup.0, 0), "Recent && Files");
        let recent = GetSubMenu(popup.0, 0);
        assert!(!recent.is_null());
        assert_eq!(GetMenuItemCount(recent), 3);
        assert_eq!(read_label(recent, 0), "Alpha.md");
        let doc1_cmd = GetMenuItemID(recent, 0) as i32;
        assert_eq!(plan.lookup(doc1_cmd), Some("doc1".into()));
        assert_ne!(GetMenuState(recent, 1, MF_BYPOSITION) & MF_SEPARATOR, 0);
        assert_eq!(read_label(recent, 2), "Pin\tCtrl+Shift+P");
        assert_ne!(GetMenuState(recent, 2, MF_BYPOSITION) & MF_CHECKED, 0);
        let pin_cmd = GetMenuItemID(recent, 2) as i32;
        assert_eq!(plan.lookup(pin_cmd), Some("pin".into()));

        // Empty submenu exists with 0 items.
        let empty = GetSubMenu(popup.0, 1);
        assert!(!empty.is_null());
        assert_eq!(GetMenuItemCount(empty), 0);

        // Disabled submenu carries MF_GRAYED and its child lookup returns None.
        assert_ne!(GetMenuState(popup.0, 2, MF_BYPOSITION) & MF_GRAYED, 0);
        let locked = GetSubMenu(popup.0, 2);
        assert!(!locked.is_null());
        assert_ne!(GetMenuState(locked, 0, MF_BYPOSITION) & MF_GRAYED, 0);
        let secret_cmd = GetMenuItemID(locked, 0) as i32;
        assert_eq!(plan.lookup(secret_cmd), None);

        // Top-level Quit item carries tab-delimited shortcut label.
        assert_eq!(read_label(popup.0, 3), "Quit\tCtrl+Q");
        let quit_cmd = GetMenuItemID(popup.0, 3) as i32;
        assert_eq!(plan.lookup(quit_cmd), Some("quit".into()));
    }

    // Depth-bounded build succeeds cleanly without overflowing stack or Win32 menu limits.
    let mut deep = TrayItem::action("leaf", "Leaf");
    for i in (0..(MAX_SUBMENU_DEPTH + 4)).rev() {
        deep = TrayItem::submenu(format!("L{i}"), vec![deep]);
    }
    let deep_plan = plan_win32_menu(&[deep]);
    let deep_popup = build_popup_menu(&deep_plan.entries).expect("create depth-bounded menu");
    // SAFETY: `deep_popup.0` is live on this thread.
    unsafe {
        let mut cursor = deep_popup.0;
        let mut levels = 0usize;
        while GetMenuItemCount(cursor) > 0 {
            let child = GetSubMenu(cursor, 0);
            assert!(!child.is_null());
            levels += 1;
            cursor = child;
        }
        assert_eq!(levels, MAX_SUBMENU_DEPTH + 1);
    }
}

#[test]
fn refresh_theme_rebuilds_template_icon_and_emits_theme_changed() {
    let events = Arc::new(Mutex::new(Vec::new()));
    let cb_events = events.clone();
    let context = test_context(Vec::new(), false, move |ev| {
        cb_events.lock().unwrap().push(ev);
    });
    let h1 = 0x1010usize as HICON;
    let h2 = 0x2020usize as HICON;
    let h3 = 0x3030usize as HICON;
    let h4 = 0x4040usize as HICON;
    context.icon.set(h1);
    context.icon_state.set(IconState::Registered);
    *context.template_icon.borrow_mut() =
        Some(TrayIcon::rgba(1, 1, vec![0, 0, 0, 255]).template(true));
    context.taskbar_dark.set(true);
    context.applied_dark.set(Some(true));

    // Unchanged theme does nothing.
    let mut modifies = 0usize;
    let mut destroyed = Vec::new();
    assert!(!refresh_theme(
        &context,
        true,
        |_, _| panic!("must not rebuild unchanged theme"),
        || { modifies += 1; true },
        |old| destroyed.push(old),
    ));
    assert_eq!(modifies, 0);
    assert!(destroyed.is_empty());

    // Dark -> light rebuilds template icon, calls NIM_MODIFY, destroys old, emits ThemeChanged(false).
    let mut built_dark = Vec::new();
    assert!(refresh_theme(
        &context,
        false,
        |icon, dark| { assert!(icon.template); built_dark.push(dark); h2 },
        || { modifies += 1; true },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h2);
    assert_eq!(built_dark, vec![false]);
    assert_eq!(modifies, 1);
    assert_eq!(destroyed, vec![h1]);

    // While Pending, light -> dark swaps icon without calling NIM_MODIFY.
    context.icon_state.set(IconState::Pending);
    assert!(refresh_theme(
        &context,
        true,
        |_, dark| { built_dark.push(dark); h3 },
        || { modifies += 1; true },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h3);
    assert_eq!(modifies, 1);
    assert_eq!(destroyed, vec![h1, h2]);

    // While Pending, applied_dark remains None until delivered to Explorer.
    assert_eq!(context.applied_dark.get(), None);

    // Null replacement during a theme change keeps the current icon and skips NIM_MODIFY,
    // leaving applied_dark stale while updating taskbar_dark and emitting ThemeChanged once.
    context.icon_state.set(IconState::Registered);
    context.applied_dark.set(Some(true));
    assert!(refresh_theme(
        &context,
        false,
        |_, _| ptr::null_mut(),
        || {
            modifies += 1;
            true
        },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h3);
    assert!(!context.taskbar_dark.get());
    assert_eq!(context.applied_dark.get(), Some(true));
    assert_eq!(modifies, 1);

    // Same-theme retry after null creation rebuilds without emitting ThemeChanged; if NIM_MODIFY
    // fails, applied_dark clears to None so the next same-theme refresh retries again.
    let h3b = 0x3535usize as HICON;
    let h3c = 0x3636usize as HICON;
    assert!(!refresh_theme(
        &context,
        false,
        |_, _| h3b,
        || {
            modifies += 1;
            false
        },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h3b);
    assert_eq!(context.applied_dark.get(), None);
    assert_eq!(modifies, 2);

    assert!(!refresh_theme(
        &context,
        false,
        |_, _| h3c,
        || {
            modifies += 1;
            true
        },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h3c);
    assert_eq!(context.applied_dark.get(), Some(false));
    assert_eq!(modifies, 3);

    // Failed handle_update preserves template_icon and applied_dark; non-template clears both.
    context.model.lock().unwrap().pending_icon = Some(TrayIcon::rgba(1, 1, vec![1, 2, 3, 255]));
    handle_update(&context, |_| ptr::null_mut(), |_| true, |old| destroyed.push(old));
    assert!(context.template_icon.borrow().is_some());
    assert_eq!(context.applied_dark.get(), Some(false));

    context.model.lock().unwrap().pending_icon = Some(TrayIcon::rgba(1, 1, vec![255, 0, 0, 255]));
    handle_update(&context, |_| h4, |_| true, |old| destroyed.push(old));
    assert!(context.template_icon.borrow().is_none());
    assert_eq!(context.applied_dark.get(), None);
    assert!(refresh_theme(
        &context,
        true,
        |_, _| panic!("non-template icon must not rebuild on theme change"),
        || {
            modifies += 1;
            true
        },
        |old| destroyed.push(old),
    ));
    assert_eq!(context.icon.get(), h4);
    assert_eq!(modifies, 3);

    // Template handle_update sets applied_dark only when Shell_NotifyIconW succeeds.
    let h5 = 0x5050usize as HICON;
    let h6 = 0x6060usize as HICON;
    context.model.lock().unwrap().pending_icon =
        Some(TrayIcon::rgba(1, 1, vec![0, 0, 0, 255]).template(true));
    handle_update(&context, |_| h5, |_| false, |old| destroyed.push(old));
    assert!(context.template_icon.borrow().is_some());
    assert_eq!(context.applied_dark.get(), None);

    context.model.lock().unwrap().pending_icon =
        Some(TrayIcon::rgba(1, 1, vec![0, 0, 0, 255]).template(true));
    handle_update(&context, |_| h6, |_| true, |old| destroyed.push(old));
    assert!(context.template_icon.borrow().is_some());
    assert_eq!(context.applied_dark.get(), Some(true));
    assert_eq!(destroyed, vec![h1, h2, h3, h3b, h3c, h4, h5]);

    assert_eq!(
        *events.lock().unwrap(),
        vec![
            TrayEvent::ThemeChanged(false),
            TrayEvent::ThemeChanged(true),
            TrayEvent::ThemeChanged(false),
            TrayEvent::ThemeChanged(true),
        ]
    );
}

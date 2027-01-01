//! Headless-safe Windows smoke tests verifying real Win32 popup `HWND` styles, zero focus/activation
//! steal (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, `WM_MOUSEACTIVATE == MA_NOACTIVATE`), DPI &
//! monitor work-area queries, parent subclass lifecycle forwarding, and clean `HWND` teardown.

#![allow(unsafe_code)]

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW, HTCLIENT,
    HTTRANSPARENT, IsWindow, IsWindowVisible, MA_NOACTIVATE, SendMessageW, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::popup::PopupId;

use super::geometry::{PhysicalRect, dpi_to_scale};
use super::input::{PopupWindowData, Win32EventInbox};
use super::machine::{
    EX_WS_EX_NOACTIVATE, EX_WS_EX_NOREDIRECTIONBITMAP, EX_WS_EX_TOOLWINDOW, EX_WS_EX_TOPMOST,
    EX_WS_EX_TRANSPARENT, STYLE_WS_CLIPCHILDREN, STYLE_WS_CLIPSIBLINGS, STYLE_WS_POPUP,
    resolve_popup_window_chrome,
};
use super::window::{
    ParentSubclassGuard, create_popup_hwnd, destroy_popup_hwnd, hide_popup_hwnd,
    is_hwnd_on_current_thread, move_resize_popup_hwnd, query_monitor_work_area, query_window_dpi,
    reveal_popup_hwnd,
};

#[test]
fn style_constants_match_windows_sys_definitions() {
    assert_eq!(STYLE_WS_POPUP, WS_POPUP);
    assert_eq!(STYLE_WS_CLIPSIBLINGS, WS_CLIPSIBLINGS);
    assert_eq!(STYLE_WS_CLIPCHILDREN, WS_CLIPCHILDREN);
    assert_eq!(EX_WS_EX_TOPMOST, WS_EX_TOPMOST);
    assert_eq!(EX_WS_EX_TRANSPARENT, WS_EX_TRANSPARENT);
    assert_eq!(EX_WS_EX_TOOLWINDOW, WS_EX_TOOLWINDOW);
    assert_eq!(EX_WS_EX_NOACTIVATE, WS_EX_NOACTIVATE);
    assert_eq!(EX_WS_EX_NOREDIRECTIONBITMAP, WS_EX_NOREDIRECTIONBITMAP);
}

#[test]
fn native_popup_hwnd_creates_non_activating_and_tears_down_cleanly() {
    let inbox = Win32EventInbox::new();
    let data = PopupWindowData::new(PopupId::from_raw(42), false, 1.0, inbox.clone());
    let chrome = resolve_popup_window_chrome(Some(22621), true, false, false);
    let rect = PhysicalRect::new(64, 64, 180, 120);

    let hwnd: HWND =
        create_popup_hwnd(std::ptr::null_mut(), rect, chrome, data.clone()).expect("popup HWND");
    // SAFETY: read-only Win32 queries and cleanup on the HWND created on this test thread.
    unsafe {
        assert_ne!(IsWindow(hwnd), 0, "popup HWND must be live");
        assert!(is_hwnd_on_current_thread(hwnd));
        assert_eq!(
            IsWindowVisible(hwnd),
            0,
            "popup HWND must start hidden until first GPU frame presents"
        );

        let style = GetWindowLongPtrW(hwnd, GWL_STYLE) as u32;
        let ex_style = GetWindowLongPtrW(hwnd, GWL_EXSTYLE) as u32;
        assert_ne!(style & WS_POPUP, 0, "must carry WS_POPUP");
        assert_ne!(
            ex_style & WS_EX_NOACTIVATE,
            0,
            "must carry WS_EX_NOACTIVATE"
        );
        assert_ne!(
            ex_style & WS_EX_TOOLWINDOW,
            0,
            "must carry WS_EX_TOOLWINDOW"
        );
        assert_ne!(
            ex_style & WS_EX_NOREDIRECTIONBITMAP,
            0,
            "DirectComposition popup must carry WS_EX_NOREDIRECTIONBITMAP"
        );

        // Clicking a popup must return MA_NOACTIVATE (zero activation steal).
        let activate_reply = SendMessageW(hwnd, WM_MOUSEACTIVATE, 0, 0);
        assert_eq!(
            activate_reply, MA_NOACTIVATE as isize,
            "WM_MOUSEACTIVATE must return MA_NOACTIVATE"
        );

        // DPI and monitor work area queries succeed on a live HWND.
        let dpi = query_window_dpi(hwnd);
        let scale = dpi_to_scale(dpi, 1.0);
        assert!(scale.is_finite() && scale >= 0.5 && scale <= 8.0);
        if let Some(work) = query_monitor_work_area(hwnd, (64, 64)) {
            assert!(work.is_non_empty(), "monitor work area should be non-empty");
        }

        // Revealing via SW_SHOWNOACTIVATE must never steal foreground activation.
        let fg_before = GetForegroundWindow();
        reveal_popup_hwnd(hwnd);
        assert_ne!(IsWindowVisible(hwnd), 0);
        let fg_after = GetForegroundWindow();
        assert_ne!(
            fg_after, hwnd,
            "SW_SHOWNOACTIVATE must never make the popup the foreground window (before={fg_before:?})"
        );

        move_resize_popup_hwnd(hwnd, PhysicalRect::new(80, 96, 200, 140));
        hide_popup_hwnd(hwnd);
        assert_eq!(IsWindowVisible(hwnd), 0);

        data.mark_closing();
        destroy_popup_hwnd(hwnd);
        assert_eq!(IsWindow(hwnd), 0, "DestroyWindow must destroy popup HWND");
    }
}

#[test]
fn owned_popup_hwnd_records_parent_owner_relationship() {
    let inbox = Win32EventInbox::new();
    let parent_data = PopupWindowData::new(PopupId::from_raw(1), false, 1.0, inbox.clone());
    let child_data = PopupWindowData::new(PopupId::from_raw(2), false, 1.0, inbox);
    let chrome = resolve_popup_window_chrome(Some(22621), false, false, false);

    let owner = create_popup_hwnd(
        std::ptr::null_mut(),
        PhysicalRect::new(40, 40, 160, 120),
        chrome,
        parent_data.clone(),
    )
    .expect("owner HWND");
    let child = create_popup_hwnd(
        owner,
        PhysicalRect::new(204, 40, 140, 100),
        chrome,
        child_data.clone(),
    )
    .expect("child HWND");

    // SAFETY: read-only `GetWindow(GW_OWNER)` query and ordered child-before-owner cleanup.
    unsafe {
        assert_eq!(
            GetWindow(child, GW_OWNER),
            owner,
            "owned popup must preserve GW_OWNER chain for z-order above parent"
        );
        child_data.mark_closing();
        destroy_popup_hwnd(child);
        parent_data.mark_closing();
        destroy_popup_hwnd(owner);
        assert_eq!(IsWindow(child), 0);
        assert_eq!(IsWindow(owner), 0);
    }
}

#[test]
fn parent_subclass_guard_uses_unique_ids_and_handles_destroy_before_drop() {
    use winit::platform::windows::{create_standalone_hwnd, destroy_standalone_hwnd, is_rune_hwnd};

    let inbox_a = Win32EventInbox::new();
    let inbox_b = Win32EventInbox::new();
    let raw = create_standalone_hwnd(WS_POPUP, 0, [20, 20, 120, 80], false).expect("host HWND");
    let hwnd = raw as HWND;

    let guard_a = ParentSubclassGuard::install(hwnd, inbox_a).expect("guard A");
    let guard_b = ParentSubclassGuard::install(hwnd, inbox_b).expect("guard B");
    assert_ne!(
        guard_a.subclass_id(),
        guard_b.subclass_id(),
        "concurrent guards on one HWND must have distinct hook tokens"
    );
    assert!(guard_a.is_installed());
    assert!(guard_b.is_installed());

    // Destroy the HWND *before* dropping either guard: WM_NCDESTROY must clear `installed` on both
    // guards so their Drop impls never touch a destroyed/recycled HWND.
    destroy_standalone_hwnd(raw);
    assert!(!is_rune_hwnd(raw));
    assert!(!guard_a.is_installed());
    assert!(!guard_b.is_installed());
    drop(guard_a);
    drop(guard_b);
}

#[test]
fn passive_popup_hwnd_returns_httransparent_and_interactive_returns_htclient() {
    let inbox = Win32EventInbox::new();
    let rect = PhysicalRect::new(64, 64, 180, 120);
    let inside_lparam =
        ((((rect.y + 16) as u32 & 0xFFFF) << 16) | ((rect.x + 16) as u32 & 0xFFFF)) as isize;

    let passive_data = PopupWindowData::new(PopupId::from_raw(70), true, 1.0, inbox.clone());
    let passive_chrome = resolve_popup_window_chrome(Some(22621), true, false, true);
    let passive_hwnd = create_popup_hwnd(
        std::ptr::null_mut(),
        rect,
        passive_chrome,
        passive_data.clone(),
    )
    .expect("passive popup HWND");

    let interactive_data = PopupWindowData::new(PopupId::from_raw(71), false, 1.0, inbox);
    let interactive_chrome = resolve_popup_window_chrome(Some(22621), true, false, false);
    let interactive_hwnd = create_popup_hwnd(
        std::ptr::null_mut(),
        rect,
        interactive_chrome,
        interactive_data.clone(),
    )
    .expect("interactive popup HWND");

    // SAFETY: read-only style queries, synchronous WM_NCHITTEST dispatch, and cleanup on HWNDs
    // created on this test thread.
    unsafe {
        let passive_ex = GetWindowLongPtrW(passive_hwnd, GWL_EXSTYLE) as u32;
        assert_ne!(
            passive_ex & WS_EX_TRANSPARENT,
            0,
            "passive popup HWND must carry WS_EX_TRANSPARENT"
        );
        assert_eq!(
            SendMessageW(passive_hwnd, WM_NCHITTEST, 0, inside_lparam),
            HTTRANSPARENT as isize,
            "passive popup WM_NCHITTEST must return HTTRANSPARENT (-1) for click-through"
        );

        let interactive_ex = GetWindowLongPtrW(interactive_hwnd, GWL_EXSTYLE) as u32;
        assert_eq!(
            interactive_ex & WS_EX_TRANSPARENT,
            0,
            "interactive popup HWND must not carry WS_EX_TRANSPARENT"
        );
        assert_eq!(
            SendMessageW(interactive_hwnd, WM_NCHITTEST, 0, inside_lparam),
            HTCLIENT as isize,
            "interactive popup WM_NCHITTEST inside rect must return HTCLIENT"
        );

        passive_data.mark_closing();
        destroy_popup_hwnd(passive_hwnd);
        interactive_data.mark_closing();
        destroy_popup_hwnd(interactive_hwnd);
        assert_eq!(IsWindow(passive_hwnd), 0);
        assert_eq!(IsWindow(interactive_hwnd), 0);
    }
}

fn insert_open_test_popup_with(
    backend: &mut super::Win32PopupBackend,
    id: PopupId,
    owner_hwnd: HWND,
    parent_popup: Option<PopupId>,
    placement: crate::popup::PopupPlacement,
    rect: PhysicalRect,
    logical_rect: crate::popup::PopupAnchorRect,
    passive: bool,
    scale: f32,
) -> (HWND, std::rc::Rc<PopupWindowData>) {
    use super::machine::{Win32PopupEvent, Win32PopupState, step_lifecycle};

    let data = PopupWindowData::new(id, passive, scale, backend.inbox.clone());
    let chrome = resolve_popup_window_chrome(Some(22621), false, false, passive);
    let hwnd = create_popup_hwnd(owner_hwnd, rect, chrome, data.clone())
        .expect("test popup HWND");
    let mut state = Win32PopupState::Closed;
    drop(step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: rect,
            logical_rect,
            scale_factor: scale,
            configure_serial: 1,
            grab_attached: false,
        },
    ));
    drop(step_lifecycle(
        &mut state,
        Win32PopupEvent::FramePresented {
            configure_serial: 1,
        },
    ));
    backend.popups.insert(
        id,
        super::Win32PopupEntry {
            surface: None,
            state,
            hwnd,
            parent_popup,
            placement,
            translucent: false,
            requested_shadow_insets: 0.0,
            effective_shadow_insets: 0.0,
            window_data: data.clone(),
        },
    );
    backend.creation_order.push(id);
    backend.inbox.register_live_popup(id, false, false);
    (hwnd, data)
}

fn insert_open_test_popup(
    backend: &mut super::Win32PopupBackend,
    id: PopupId,
    passive: bool,
    scale: f32,
) -> (HWND, std::rc::Rc<PopupWindowData>) {
    use crate::popup::{PopupAnchorRect, PopupPlacement};

    let rect = PhysicalRect::new(80, 80, 200, 140);
    let logical_rect = PopupAnchorRect::new(80.0, 80.0, 200.0, 140.0);
    let placement = PopupPlacement::at_point(80.0, 80.0, (200.0, 140.0));
    insert_open_test_popup_with(
        backend,
        id,
        std::ptr::null_mut(),
        None,
        placement,
        rect,
        logical_rect,
        passive,
        scale,
    )
}

#[test]
fn popup_drop_target_registers_scales_defers_wake_and_preserves_order() {
    use std::cell::Cell;
    use std::path::PathBuf;
    use std::rc::Rc;

    use rune_host::platform::win32::drop_target::imp::{DESTS, Target, install_hwnd, push};
    use rune_transfer::drag_out::{DragOperation, DragOperations};
    use rune_win32::Win32::Foundation::{POINT, POINTL};
    use rune_win32::Win32::Graphics::Gdi::ClientToScreen;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        DispatchMessageW, MSG, PM_REMOVE, PeekMessageW,
    };

    use super::input::Win32Event;
    use crate::Mods;
    use crate::popup::host::backend::PopupDropInterest;
    use crate::popup::{BackendEvent, PopupBackend};
    use crate::window::FileStep;

    let mut backend = super::Win32PopupBackend::new();
    let wakes = Rc::new(Cell::new(0usize));
    let wakes_cb = Rc::clone(&wakes);
    backend.set_waker(None, Some(Rc::new(move || wakes_cb.set(wakes_cb.get() + 1))));

    let passive_id = PopupId::from_raw(90);
    let (_passive_hwnd, passive_data) = insert_open_test_popup(&mut backend, passive_id, true, 1.0);
    let id = PopupId::from_raw(91);
    let (hwnd, data) = insert_open_test_popup(&mut backend, id, false, 2.0);

    // Passive popups must never register an OLE drop target.
    backend.set_drop_interest(
        passive_id,
        PopupDropInterest { files: true, text: false },
        None,
    );
    assert!(passive_data.drop_target_key().is_none());

    // Interactive popup registers once and updates interest in place without churning the token.
    backend.set_drop_interest(id, PopupDropInterest { files: true, text: false }, None);
    let (key, token) = data.drop_target_key().expect("interactive popup drop target");
    assert_eq!(key, hwnd as isize);
    assert!(install_hwnd(hwnd).is_none(), "HWND must already be registered in DESTS");

    backend.set_drop_interest(id, PopupDropInterest { files: true, text: true }, None);
    assert_eq!(data.drop_target_key(), Some((key, token)));

    // Drop coordinates must follow `PopupWindowData::scale` rather than `GetDpiForWindow`.
    let mut screen = POINT { x: 40, y: 60 };
    // SAFETY: `hwnd` is our own live popup window on this thread.
    unsafe { assert_ne!(ClientToScreen(hwnd, &mut screen), 0); }
    let at = Target { hwnd: key, token }.at(POINTL { x: screen.x, y: screen.y });
    assert_eq!(at, (20.0, 30.0));

    // Steps pushed from the OLE callback coalesce consecutive moves, stay ordered before later
    // inbox events, and defer the host waker until the posted message is dispatched.
    let allowed = DragOperations::COPY;
    let mods = Mods::default();
    let file = PathBuf::from("dropped.txt");
    assert!(push(
        key,
        token,
        FileStep::EnterWith {
            paths: vec![file.clone()],
            at: (10.0, 10.0),
            mods,
            allowed,
            operation: None,
        },
    ));
    assert!(push(
        key,
        token,
        FileStep::MoveWith { at: (12.0, 12.0), mods, allowed, operation: None },
    ));
    assert!(push(
        key,
        token,
        FileStep::MoveWith { at: (20.0, 30.0), mods, allowed, operation: None },
    ));
    assert!(push(
        key,
        token,
        FileStep::DropWith {
            paths: vec![file.clone()],
            at: (20.0, 30.0),
            mods,
            allowed,
            operation: Some(DragOperation::Copy),
        },
    ));
    assert_eq!(wakes.get(), 0, "waker must not fire synchronously inside an OLE callback");

    // SAFETY: drains posted messages for our own live test `hwnd` on this thread.
    unsafe {
        let mut msg: MSG = std::mem::zeroed();
        while PeekMessageW(&mut msg, hwnd, 0, 0, PM_REMOVE) != 0 {
            DispatchMessageW(&msg);
        }
    }
    assert_eq!(wakes.get(), 1, "deferred drop wake must coalesce and fire once");

    backend.inbox.push(Win32Event::ParentDeactivated);
    let drained = backend.drain_events();
    assert_eq!(drained.len(), 4, "expected Enter, coalesced Move, Drop, ParentDeactivated");
    assert!(matches!(&drained[0], BackendEvent::FileDrop { id: got, step } if *got == id && matches!(**step, FileStep::EnterWith { .. })));
    assert!(matches!(&drained[1], BackendEvent::FileDrop { id: got, step } if *got == id && matches!(**step, FileStep::MoveWith { at: (20.0, 30.0), .. })));
    assert!(matches!(&drained[2], BackendEvent::FileDrop { id: got, step } if *got == id && matches!(**step, FileStep::DropWith { .. })));
    assert!(matches!(&drained[3], BackendEvent::ParentDeactivated));

    backend.set_drop_feedback(id, None);

    // Clearing interest revokes immediately; re-registering and destroying revokes cleanly too.
    backend.set_drop_interest(id, PopupDropInterest::default(), None);
    assert!(data.drop_target_key().is_none());
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));

    backend.set_drop_interest(id, PopupDropInterest { files: true, text: false }, None);
    assert!(data.drop_target_key().is_some());
    backend.destroy(id);
    backend.destroy(passive_id);
    assert!(data.drop_target_key().is_none());
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));
    // SAFETY: read-only `IsWindow` check on destroyed test HWND.
    unsafe { assert_eq!(IsWindow(hwnd), 0); }
}

#[test]
fn popup_drop_target_revokes_immediately_on_external_hwnd_destroy() {
    use rune_host::platform::win32::drop_target::imp::DESTS;
    use rune_win32::Win32::UI::WindowsAndMessaging::DestroyWindow;

    use crate::popup::host::backend::PopupDropInterest;
    use crate::popup::{BackendEvent, PopupBackend};

    let mut backend = super::Win32PopupBackend::new();
    let id = PopupId::from_raw(92);
    let (hwnd, data) = insert_open_test_popup(&mut backend, id, false, 1.0);
    let key = hwnd as isize;

    backend.set_drop_interest(id, PopupDropInterest { files: true, text: false }, None);
    assert!(data.drop_target_key().is_some());
    assert!(DESTS.with(|d| d.borrow().contains_key(&key)));

    // Simulate external destruction (e.g. owner window destroyed) without `mark_closing`.
    // SAFETY: `hwnd` was created on this test thread with no GPU surface attached.
    unsafe { DestroyWindow(hwnd); }

    assert!(
        data.drop_target_key().is_none(),
        "WM_DESTROY must revoke the OLE drop target immediately, before drain_events"
    );
    assert!(DESTS.with(|d| !d.borrow().contains_key(&key)));

    let drained = backend.drain_events();
    assert!(drained.iter().any(|ev| matches!(ev, BackendEvent::PopupDone { id: got } if *got == id)));
}

#[test]
fn reactive_popup_follows_parent_hwnd_move_while_non_reactive_dismisses() {
    use rune_win32::Win32::Foundation::RECT;
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        GetWindowRect, SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos,
    };
    use winit::platform::windows::{create_standalone_hwnd, destroy_standalone_hwnd};

    use super::window::query_client_origin;
    use crate::popup::{BackendEvent, PopupBackend, PopupPlacement};

    let raw_parent =
        create_standalone_hwnd(WS_POPUP, 0, [60, 60, 400, 300], false).expect("parent HWND");
    let parent_hwnd = raw_parent as HWND;

    let mut backend = super::Win32PopupBackend::new();
    backend.ensure_parent_subclass(parent_hwnd);

    let origin0 = query_client_origin(parent_hwnd).expect("initial parent origin");
    let reactive_placement = PopupPlacement::at_point(40.0, 40.0, (200.0, 100.0)).reactive(true);
    let (resolved0, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        parent_hwnd,
        origin0,
        &reactive_placement,
        1.0,
        4096,
        0.0,
    );
    let static_placement = PopupPlacement::at_point(10.0, 10.0, (120.0, 60.0));
    let (static_resolved, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        parent_hwnd,
        origin0,
        &static_placement,
        1.0,
        4096,
        0.0,
    );

    // 1. Default non-reactive popup alone still emits BackendEvent::ParentMoved on WM_MOVE.
    let solo_static = PopupId::from_raw(100);
    let _ = insert_open_test_popup_with(
        &mut backend,
        solo_static,
        parent_hwnd,
        None,
        static_placement,
        static_resolved.physical_rect,
        static_resolved.logical_rect,
        false,
        static_resolved.scale_factor,
    );
    // SAFETY: moves our own test parent HWND on this thread, triggering WM_MOVE.
    unsafe {
        SetWindowPos(
            parent_hwnd,
            std::ptr::null_mut(),
            90,
            80,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    let solo_events = backend.drain_events();
    assert!(
        solo_events.iter().any(|ev| matches!(ev, BackendEvent::ParentMoved)),
        "non-reactive popup must preserve default ParentMoved dismissal: {solo_events:?}"
    );
    backend.destroy(solo_static);

    // 2. Mixed stack: reactive parent + reactive child follow the moved parent HWND while a
    //    non-reactive sibling emits ParentMovedPopup without dismissing reactive popups.
    let origin1 = query_client_origin(parent_hwnd).expect("origin after first move");
    let (r_res1, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        parent_hwnd,
        origin1,
        &reactive_placement,
        resolved0.scale_factor,
        4096,
        0.0,
    );
    let reactive_id = PopupId::from_raw(101);
    let (reactive_hwnd, _) = insert_open_test_popup_with(
        &mut backend,
        reactive_id,
        parent_hwnd,
        None,
        reactive_placement,
        r_res1.physical_rect,
        r_res1.logical_rect,
        false,
        r_res1.scale_factor,
    );
    let child_placement = PopupPlacement::at_point(20.0, 20.0, (100.0, 50.0)).reactive(true);
    let (c_res1, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        reactive_hwnd,
        (r_res1.physical_rect.x, r_res1.physical_rect.y),
        &child_placement,
        r_res1.scale_factor,
        4096,
        0.0,
    );
    let child_id = PopupId::from_raw(102);
    let (child_hwnd, _) = insert_open_test_popup_with(
        &mut backend,
        child_id,
        reactive_hwnd,
        Some(reactive_id),
        child_placement,
        c_res1.physical_rect,
        c_res1.logical_rect,
        false,
        c_res1.scale_factor,
    );
    let static_id = PopupId::from_raw(103);
    let _ = insert_open_test_popup_with(
        &mut backend,
        static_id,
        parent_hwnd,
        None,
        static_placement,
        static_resolved.physical_rect,
        static_resolved.logical_rect,
        false,
        static_resolved.scale_factor,
    );

    // Move parent by (+50, +30).
    // SAFETY: moves our own test parent HWND on this thread, triggering WM_MOVE.
    unsafe {
        SetWindowPos(
            parent_hwnd,
            std::ptr::null_mut(),
            140,
            110,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    let origin2 = query_client_origin(parent_hwnd).expect("origin after second move");
    let dx = origin2.0 - origin1.0;
    let dy = origin2.1 - origin1.1;
    assert_ne!((dx, dy), (0, 0), "SetWindowPos must move parent client origin");

    let mixed_events = backend.drain_events();
    assert!(
        !mixed_events.iter().any(|ev| matches!(ev, BackendEvent::ParentMoved)),
        "reactive popups must suppress host-wide ParentMoved: {mixed_events:?}"
    );
    assert!(
        mixed_events
            .iter()
            .any(|ev| matches!(ev, BackendEvent::ParentMovedPopup { id } if *id == static_id)),
        "non-reactive sibling must dismiss via ParentMovedPopup: {mixed_events:?}"
    );
    assert!(
        !mixed_events.iter().any(|ev| matches!(
            ev,
            BackendEvent::ParentMovedPopup { id } if *id == reactive_id || *id == child_id
        )),
        "reactive chain must not dismiss: {mixed_events:?}"
    );

    let (expected_r, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        parent_hwnd,
        origin2,
        &reactive_placement,
        r_res1.scale_factor,
        4096,
        0.0,
    );
    let (expected_c, _) = super::Win32PopupBackend::resolve_placement_for_owner(
        reactive_hwnd,
        (expected_r.physical_rect.x, expected_r.physical_rect.y),
        &child_placement,
        expected_r.scale_factor,
        4096,
        0.0,
    );
    // SAFETY: read-only GetWindowRect on live test HWNDs owned by this thread.
    unsafe {
        let mut r_rect: RECT = std::mem::zeroed();
        assert_ne!(GetWindowRect(reactive_hwnd, &mut r_rect), 0);
        assert_eq!(
            (r_rect.left, r_rect.top),
            (expected_r.physical_rect.x, expected_r.physical_rect.y)
        );
        let mut c_rect: RECT = std::mem::zeroed();
        assert_ne!(GetWindowRect(child_hwnd, &mut c_rect), 0);
        assert_eq!(
            (c_rect.left, c_rect.top),
            (expected_c.physical_rect.x, expected_c.physical_rect.y)
        );
    }

    backend.shutdown();
    destroy_standalone_hwnd(raw_parent);
}

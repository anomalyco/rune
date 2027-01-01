//! Headless-safe Windows smoke tests verifying real Win32 popup `HWND` styles, zero focus/activation
//! steal (`WS_EX_NOACTIVATE`, `WS_EX_TOOLWINDOW`, `WM_MOUSEACTIVATE == MA_NOACTIVATE`), DPI &
//! monitor work-area queries, parent subclass lifecycle forwarding, and clean `HWND` teardown.

#![allow(unsafe_code)]

use rune_win32::Win32::Foundation::HWND;
use rune_win32::Win32::UI::WindowsAndMessaging::{
    GW_OWNER, GWL_EXSTYLE, GWL_STYLE, GetForegroundWindow, GetWindow, GetWindowLongPtrW, HTCLIENT,
    HTTRANSPARENT, IsWindow, IsWindowVisible, MA_NOACTIVATE, SendMessageW, WM_MOUSEACTIVATE,
    WM_NCHITTEST, WS_CLIPCHILDREN, WS_CLIPSIBLINGS, WS_EX_LAYERED, WS_EX_NOACTIVATE, WS_EX_NOREDIRECTIONBITMAP,
    WS_EX_TOOLWINDOW, WS_EX_TOPMOST, WS_EX_TRANSPARENT, WS_POPUP,
};

use crate::popup::PopupId;

use super::geometry::{PhysicalRect, dpi_to_scale};
use super::input::{PopupWindowData, Win32EventInbox};
use super::machine::{
    EX_WS_EX_LAYERED, EX_WS_EX_NOACTIVATE, EX_WS_EX_NOREDIRECTIONBITMAP, EX_WS_EX_TOOLWINDOW, EX_WS_EX_TOPMOST,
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
    assert_eq!(EX_WS_EX_LAYERED, WS_EX_LAYERED);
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

fn insert_open_test_popup(
    backend: &mut super::Win32PopupBackend,
    id: PopupId,
    passive: bool,
    scale: f32,
) -> (HWND, std::rc::Rc<PopupWindowData>) {
    use super::machine::{Win32PopupEvent, Win32PopupState, step_lifecycle};
    use crate::popup::PopupAnchorRect;

    let rect = PhysicalRect::new(80, 80, 200, 140);
    let data = PopupWindowData::new(id, passive, scale, backend.inbox.clone());
    let chrome = resolve_popup_window_chrome(Some(22621), false, false, passive);
    let hwnd = create_popup_hwnd(std::ptr::null_mut(), rect, chrome, data.clone())
        .expect("test popup HWND");
    let mut state = Win32PopupState::Closed;
    drop(step_lifecycle(
        &mut state,
        Win32PopupEvent::BeginOpen {
            physical_rect: rect,
            logical_rect: PopupAnchorRect::new(80.0, 80.0, 200.0, 140.0),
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
            parent_popup: None,
            placement: crate::popup::PopupPlacement::at_point(80.0, 80.0, (200.0, 140.0)),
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
fn reactive_popup_follows_parent_move_and_dismisses_non_reactive_sibling() {
    use rune_win32::Win32::UI::WindowsAndMessaging::{
        SWP_NOACTIVATE, SWP_NOSIZE, SWP_NOZORDER, SetWindowPos, WM_ENTERSIZEMOVE,
    };
    use winit::platform::windows::{create_standalone_hwnd, destroy_standalone_hwnd};

    use super::machine::{Win32PopupEvent, Win32PopupState, step_lifecycle};
    use super::window::query_client_origin;
    use crate::popup::{BackendEvent, PopupBackend, PopupPlacement};

    let wa = query_monitor_work_area(std::ptr::null_mut(), (100, 100));
    let (start_x, start_y) = wa.map_or((80, 80), |w| (w.left + 80, w.top + 80));
    let raw = create_standalone_hwnd(WS_POPUP, 0, [start_x, start_y, 200, 160], false)
        .expect("parent HWND");
    let parent_hwnd = raw as HWND;
    let initial_origin = query_client_origin(parent_hwnd).expect("initial parent origin");

    let mut backend = super::Win32PopupBackend::new();
    backend.ensure_parent_subclass(parent_hwnd);

    let insert_placed = |backend: &mut super::Win32PopupBackend,
                         id: PopupId,
                         parent_popup: Option<PopupId>,
                         placement: PopupPlacement|
     -> (HWND, super::geometry::ResolvedWin32Popup) {
        let (owner_hwnd, origin) = backend
            .resolve_owner_and_origin(parent_hwnd, parent_popup)
            .expect("owner origin");
        let (resolved, bleed) = super::Win32PopupBackend::resolve_placement_for_owner(
            owner_hwnd,
            origin,
            &placement,
            1.0,
            super::surface::live_max_texture_dim(),
            0.0,
        );
        let data = PopupWindowData::new(id, false, resolved.scale_factor, backend.inbox.clone());
        let chrome = resolve_popup_window_chrome(Some(22621), false, false, false);
        let hwnd = create_popup_hwnd(owner_hwnd, resolved.physical_rect, chrome, data.clone())
            .expect("popup HWND");
        let serial = backend.alloc_configure_serial();
        let mut state = Win32PopupState::Closed;
        drop(step_lifecycle(
            &mut state,
            Win32PopupEvent::BeginOpen {
                physical_rect: resolved.physical_rect,
                logical_rect: resolved.logical_rect,
                scale_factor: resolved.scale_factor,
                configure_serial: serial,
                grab_attached: false,
            },
        ));
        drop(step_lifecycle(
            &mut state,
            Win32PopupEvent::FramePresented { configure_serial: serial },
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
                effective_shadow_insets: bleed,
                window_data: data,
            },
        );
        backend.creation_order.push(id);
        backend.inbox.register_live_popup(id, false, false);
        (hwnd, resolved)
    };

    let reactive_id = PopupId::from_raw(101);
    let child_id = PopupId::from_raw(102);
    let static_id = PopupId::from_raw(103);
    let reactive_placement = PopupPlacement::at_point(20.0, 20.0, (80.0, 60.0)).reactive(true);
    let child_placement = PopupPlacement::at_point(10.0, 10.0, (40.0, 30.0)).reactive(true);
    let static_placement = PopupPlacement::at_point(20.0, 90.0, (80.0, 40.0));

    let (reactive_hwnd, reactive_init) =
        insert_placed(&mut backend, reactive_id, None, reactive_placement);
    let (child_hwnd, child_init) =
        insert_placed(&mut backend, child_id, Some(reactive_id), child_placement);
    let (_static_hwnd, _) = insert_placed(&mut backend, static_id, None, static_placement);

    // Move the parent window cleanly inside the work area; send WM_ENTERSIZEMOVE plus two moves
    // to verify consecutive ParentMoved events coalesce and only the non-reactive popup dismisses.
    let (dx, dy) = (60, 40);
    // SAFETY: synchronous messages and non-activating move on our own test-thread HWND.
    unsafe {
        SendMessageW(parent_hwnd, WM_ENTERSIZEMOVE, 0, 0);
        SetWindowPos(
            parent_hwnd,
            std::ptr::null_mut(),
            start_x + 20,
            start_y + 10,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
        SetWindowPos(
            parent_hwnd,
            std::ptr::null_mut(),
            start_x + dx,
            start_y + dy,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    assert_eq!(
        query_client_origin(parent_hwnd),
        Some((initial_origin.0 + dx, initial_origin.1 + dy))
    );

    let drained = backend.drain_events();
    assert_eq!(
        drained.len(),
        1,
        "expected only a single coalesced ParentMovedPopup for the static sibling, got {drained:?}"
    );
    assert!(matches!(drained[0], BackendEvent::ParentMovedPopup { id } if id == static_id));
    assert_eq!(
        query_client_origin(reactive_hwnd),
        Some((reactive_init.physical_rect.x + dx, reactive_init.physical_rect.y + dy)),
        "reactive root popup HWND must follow parent window move"
    );
    assert_eq!(
        query_client_origin(child_hwnd),
        Some((child_init.physical_rect.x + dx, child_init.physical_rect.y + dy)),
        "nested reactive popup HWND must follow its moved reactive parent popup"
    );
    backend.destroy(static_id);

    // Move near the bottom-right corner of the monitor work area so the anchor stays inside the
    // same monitor while the popup overflows and must re-apply flip/slide constraints.
    if let Some(w) = wa
        && w.right - w.left >= 600
        && w.bottom - w.top >= 400
    {
        let scale = reactive_init.scale_factor;
        let anchor_px = (20.0 * scale).round() as i32;
        let edge_x = w.right - anchor_px - 10;
        let edge_y = w.bottom - anchor_px - 10;
        // SAFETY: non-activating move on our own test-thread HWND.
        unsafe {
            SetWindowPos(
                parent_hwnd,
                std::ptr::null_mut(),
                edge_x,
                edge_y,
                0,
                0,
                SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
            );
        }
        let edge_events = backend.drain_events();
        assert!(
            edge_events.iter().any(|ev| matches!(
                ev,
                BackendEvent::Configured { id, rect, .. }
                    if *id == reactive_id && *rect != reactive_init.logical_rect
            )),
            "expected Configured with adjusted logical_rect near work-area edge, got {edge_events:?}"
        );
        let phys = backend.popups[&reactive_id]
            .state
            .physical_rect()
            .expect("reactive physical rect");
        assert!(phys.right() <= w.right as i64 && phys.bottom() <= w.bottom as i64);
    }

    // With only a non-reactive popup open, moving the parent still emits BackendEvent::ParentMoved.
    backend.destroy(child_id);
    backend.destroy(reactive_id);
    let only_static = PopupId::from_raw(104);
    let _ = insert_placed(&mut backend, only_static, None, static_placement);
    // SAFETY: non-activating move on our own test-thread HWND.
    unsafe {
        SetWindowPos(
            parent_hwnd,
            std::ptr::null_mut(),
            start_x,
            start_y,
            0,
            0,
            SWP_NOSIZE | SWP_NOZORDER | SWP_NOACTIVATE,
        );
    }
    let static_events = backend.drain_events();
    assert!(static_events.iter().any(|ev| matches!(ev, BackendEvent::ParentMoved)));

    backend.shutdown();
    destroy_standalone_hwnd(raw);
}

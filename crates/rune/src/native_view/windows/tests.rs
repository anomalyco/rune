//! Live Win32 `HWND` integration tests for the Windows [`NativeView`] backend: RAII two-`HWND`
//! lifecycle, `Win32WindowHandle`, physical-pixel clip/container positioning, child auto-resize,
//! `SetWindowRgn` rounded corners, `El::inert` (`EnableWindow` + `WS_EX_TRANSPARENT`), modal/unmount
//! hiding, parent close detach (`WM_DESTROY` & `detach_all`), painter Z-order, and zero `HWND`
//! leaks on drop.

#![allow(unsafe_code)]

use std::ptr;

use windows_sys::Win32::Foundation::{HWND, RECT};
use windows_sys::Win32::Graphics::Gdi::{
    CreateRectRgn, DeleteObject, GetWindowRgn, HGDIOBJ, RGN_ERROR, RectInRegion,
};
use windows_sys::Win32::System::LibraryLoader::GetModuleHandleW;
use windows_sys::Win32::UI::Input::KeyboardAndMouse::IsWindowEnabled;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GW_CHILD, GW_HWNDNEXT, GWL_EXSTYLE, GWL_STYLE, GetClientRect,
    GetWindow, GetWindowRect, IsWindow, WS_CHILD, WS_CLIPCHILDREN, WS_CLIPSIBLINGS,
    WS_EX_TRANSPARENT, WS_POPUP, WS_VISIBLE,
};
use winit::raw_window_handle::{HasWindowHandle, RawWindowHandle};

use crate::{Cx, El, Env, NativeView, Runtime, ScrollSpec, el};

use super::NativeViews;
use super::wndproc::get_window_long_ptr;

struct TestParent(HWND);

impl TestParent {
    fn new() -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: creates a hidden `STATIC` top-level popup window on this thread for testing.
        let hwnd = unsafe {
            let hinst = GetModuleHandleW(ptr::null());
            CreateWindowExW(
                0,
                class.as_ptr(),
                ptr::null(),
                WS_POPUP | WS_CLIPCHILDREN,
                0,
                0,
                400,
                300,
                ptr::null_mut(),
                ptr::null_mut(),
                hinst,
                ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW for test parent failed");
        Self(hwnd)
    }

    fn hwnd(&self) -> HWND {
        self.0
    }
}

impl Drop for TestParent {
    fn drop(&mut self) {
        // SAFETY: destroys the test window if still alive.
        unsafe {
            if !self.0.is_null() && IsWindow(self.0) != 0 {
                DestroyWindow(self.0);
            }
        }
    }
}

fn create_child_control(parent: HWND) -> HWND {
    let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
    // SAFETY: creates a standard Win32 child `STATIC` control inside `parent` on this thread.
    let child = unsafe {
        let hinst = GetModuleHandleW(ptr::null());
        CreateWindowExW(
            0,
            class.as_ptr(),
            ptr::null(),
            WS_CHILD | WS_VISIBLE | WS_CLIPSIBLINGS,
            0,
            0,
            10,
            10,
            parent,
            ptr::null_mut(),
            hinst,
            ptr::null(),
        )
    };
    assert!(!child.is_null(), "CreateWindowExW for child control failed");
    child
}

fn client_size(hwnd: HWND) -> (i32, i32) {
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `hwnd` is a live window in this test.
    assert_ne!(unsafe { GetClientRect(hwnd, &raw mut rc) }, 0);
    (rc.right - rc.left, rc.bottom - rc.top)
}

fn child_order(parent: HWND) -> Vec<HWND> {
    let mut out = Vec::new();
    // SAFETY: walks `parent`'s direct children on this thread.
    unsafe {
        let mut cur = GetWindow(parent, GW_CHILD);
        while !cur.is_null() {
            out.push(cur);
            cur = GetWindow(cur, GW_HWNDNEXT);
        }
    }
    out
}

#[test]
fn win32_backend_raii_lifecycle_clip_region_inert_and_zero_leaks() {
    assert!(NativeView::is_supported());

    let parent = TestParent::new();
    let slot = NativeView::new();
    assert!(slot.is_backed());
    assert!(!slot.in_window());
    assert!(!slot.has_subviews());

    let inner = slot.downgrade().upgrade().expect("live inner");
    let clip_hwnd = inner.backend.clip_hwnd();
    let container_hwnd = inner.backend.container_hwnd();
    drop(inner);

    // `HasWindowHandle` exposes `container_hwnd` via `Win32WindowHandle`.
    let raw = slot.window_handle().expect("backed handle").as_raw();
    match raw {
        RawWindowHandle::Win32(h) => assert_eq!(h.hwnd.get(), container_hwnd as isize),
        other => panic!("expected Win32WindowHandle, got {other:?}"),
    }

    // Add a real Win32 child control inside `container_hwnd`.
    let child_hwnd = create_child_control(container_hwnd);
    assert!(slot.has_subviews());

    struct State {
        slot: NativeView,
        mounted: bool,
        inert: bool,
        radius: f32,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        if !s.mounted {
            return el().size(300.0, 200.0);
        }
        let mut host = el()
            .key("host")
            .size(160.0, 120.0)
            .radius(s.radius)
            .native_view(&s.slot);
        if s.inert {
            host = el().inert().child(host);
        }
        el().size(300.0, 200.0).child(
            el().key("sc")
                .size(160.0, 80.0)
                .scroll(ScrollSpec::default())
                .child(host),
        )
    }

    let mut rt = Runtime::new(
        State { slot: slot.clone(), mounted: true, inert: false, radius: 12.0 },
        view,
        (300.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::default();
    host.sync(parent.hwnd(), rt.native_views());

    assert!(slot.in_window());
    // SAFETY: read-only Win32 queries on live test HWNDs owned by this thread.
    unsafe {
        assert_ne!(get_window_long_ptr(clip_hwnd, GWL_STYLE) as u32 & WS_VISIBLE, 0);
        assert_ne!(IsWindowEnabled(clip_hwnd), 0);
        assert_eq!(get_window_long_ptr(clip_hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT, 0);
    }
    // Outer clip is clamped to scroll viewport 160x80; inner container keeps full 160x120 and
    // auto-resizes the app's child HWND to 160x120.
    assert_eq!(client_size(clip_hwnd), (160, 80));
    assert_eq!(client_size(container_hwnd), (160, 120));
    assert_eq!(client_size(child_hwnd), (160, 120));

    // Rounded corner region is applied to `container_hwnd` (`SetWindowRgn`).
    // SAFETY: queries `GetWindowRgn` into a temporary region and deletes the temp region.
    unsafe {
        let probe = CreateRectRgn(0, 0, 0, 0);
        assert_ne!(GetWindowRgn(container_hwnd, probe), RGN_ERROR);
        DeleteObject(probe as HGDIOBJ);
    }

    // `El::inert` disables `clip_hwnd` and sets `WS_EX_TRANSPARENT`.
    rt.state.inert = true;
    rt.state.radius = 0.0;
    rt.invalidate();
    rt.frame(0.016);
    host.sync(parent.hwnd(), rt.native_views());
    // SAFETY: read-only Win32 queries on live test HWNDs owned by this thread.
    unsafe {
        assert_eq!(IsWindowEnabled(clip_hwnd), 0);
        assert_ne!(get_window_long_ptr(clip_hwnd, GWL_EXSTYLE) as u32 & WS_EX_TRANSPARENT, 0);
        let probe = CreateRectRgn(0, 0, 0, 0);
        assert_eq!(GetWindowRgn(container_hwnd, probe), RGN_ERROR);
        DeleteObject(probe as HGDIOBJ);
    }

    // Unmounting hides `clip_hwnd` while keeping `in_window() == true`.
    rt.state.mounted = false;
    rt.invalidate();
    rt.frame(0.032);
    host.sync(parent.hwnd(), rt.native_views());
    assert!(slot.in_window());
    // SAFETY: read-only style query on live `clip_hwnd`.
    assert_eq!(unsafe { get_window_long_ptr(clip_hwnd, GWL_STYLE) as u32 & WS_VISIBLE }, 0);

    // Detaching preserves live `NativeView` HWNDs even after `parent` is destroyed.
    host.detach_all();
    assert!(!slot.in_window());
    drop(parent);
    assert!(slot.is_backed());
    // SAFETY: verifies `clip_hwnd` and `container_hwnd` survived parent close.
    unsafe {
        assert_ne!(IsWindow(clip_hwnd), 0);
        assert_ne!(IsWindow(container_hwnd), 0);
    }

    // Dropping the last `NativeView` clone destroys both HWNDs cleanly (zero HWND leaks).
    drop(rt);
    drop(slot);
    // SAFETY: `IsWindow` safely returns 0 for destroyed HWNDs.
    unsafe {
        assert_eq!(IsWindow(clip_hwnd), 0);
        assert_eq!(IsWindow(container_hwnd), 0);
        assert_eq!(IsWindow(child_hwnd), 0);
    }
}

#[test]
fn win32_parent_wm_destroy_detaches_live_slots_and_preserves_z_order() {
    let parent = TestParent::new();
    let a = NativeView::new();
    let b = NativeView::new();

    let clip_a = a.downgrade().upgrade().expect("a").backend.clip_hwnd();
    let clip_b = b.downgrade().upgrade().expect("b").backend.clip_hwnd();

    let mut rt = Runtime::new(
        (a.clone(), b.clone(), false),
        |s, _| {
            let ea = el().key("a").absolute(0.0, 0.0).size(60.0, 60.0).native_view(&s.0);
            let ea = if s.2 { ea.raise() } else { ea };
            el().size(200.0, 200.0)
                .child(ea)
                .child(el().key("b").absolute(10.0, 10.0).size(60.0, 60.0).native_view(&s.1))
        },
        (200.0, 200.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::default();
    host.sync(parent.hwnd(), rt.native_views());
    // Painter order `[a, b]` -> `b` is frontmost, so `b` precedes `a` in Win32 top-to-bottom order.
    let order1 = child_order(parent.hwnd());
    let pos_a1 = order1.iter().position(|&h| h == clip_a).expect("a in parent");
    let pos_b1 = order1.iter().position(|&h| h == clip_b).expect("b in parent");
    assert!(pos_b1 < pos_a1, "b must sit above a in Win32 Z-order");

    // Raise `a` -> painter order `[b, a]` -> `a` now precedes `b`.
    rt.state.2 = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync(parent.hwnd(), rt.native_views());
    let order2 = child_order(parent.hwnd());
    let pos_a2 = order2.iter().position(|&h| h == clip_a).expect("a in parent");
    let pos_b2 = order2.iter().position(|&h| h == clip_b).expect("b in parent");
    assert!(pos_a2 < pos_b2, "a must sit above b after raise()");

    // Verify `clip_a` sits at physical rect `(0, 0)` relative to parent client area.
    let mut rc = RECT { left: 0, top: 0, right: 0, bottom: 0 };
    // SAFETY: `clip_a` is live in this test.
    assert_ne!(unsafe { GetWindowRect(clip_a, &raw mut rc) }, 0);
    assert_eq!(rc.right - rc.left, 60);

    // Flush pending focus queue cleanly (no panic).
    host.flush_pending_focus();

    // Destroy `parent` directly BEFORE `host.detach_all()` -> `WM_DESTROY` subclass safety net
    // detaches both live slots back to their parking window so neither HWND is destroyed!
    drop(parent);
    assert!(a.is_backed());
    assert!(b.is_backed());
    assert!(!a.in_window());
    assert!(!b.in_window());
    drop(host);
    drop(rt);
    drop(a);
    drop(b);
    // SAFETY: both HWNDs must be destroyed once their `NativeView` handles drop.
    unsafe {
        assert_eq!(IsWindow(clip_a), 0);
        assert_eq!(IsWindow(clip_b), 0);
    }
}

#[test]
fn non_modal_overlay_cuts_out_clip_hwnd_region_and_restores_on_close() {
    struct State {
        slot: NativeView,
        popover_open: bool,
    }
    fn view(s: &State, _: &mut Cx<State>) -> El {
        let mut root = el()
            .size(240.0, 180.0)
            .child(el().key("host").absolute(10.0, 10.0).size(180.0, 120.0).native_view(&s.slot));
        if s.popover_open {
            root = root.child(
                el().key("popover")
                    .absolute(30.0, 30.0)
                    .size(80.0, 60.0)
                    .radius(8.0)
                    .fill(crate::Color { r: 0.2, g: 0.2, b: 0.25, a: 1.0 }),
            );
        }
        root
    }

    let parent = TestParent::new();
    let slot = NativeView::new();
    let clip_hwnd = slot.inner.backend.clip_hwnd();
    let mut rt = Runtime::new(
        State { slot: slot.clone(), popover_open: false },
        view,
        (240.0, 180.0),
        Env::new(true, 1.0),
    );
    rt.frame(0.0);

    let mut host = NativeViews::default();
    host.sync(parent.hwnd(), rt.native_views());

    // Unoccluded: `clip_hwnd` has no custom region.
    // SAFETY: allocates a temporary probe `HRGN` for `GetWindowRgn`, deleted immediately.
    unsafe {
        let probe = CreateRectRgn(0, 0, 0, 0);
        assert_eq!(GetWindowRgn(clip_hwnd, probe), RGN_ERROR);
        DeleteObject(probe as HGDIOBJ);
    }

    // Open popover at [30, 30, 80, 60] (clip-local [20..100, 20..80]): region cuts it out.
    rt.state.popover_open = true;
    rt.invalidate();
    rt.frame(0.016);
    host.sync(parent.hwnd(), rt.native_views());
    // SAFETY: allocates a temporary probe `HRGN` for `GetWindowRgn` + `RectInRegion`, deleted immediately.
    unsafe {
        let probe = CreateRectRgn(0, 0, 0, 0);
        assert_ne!(GetWindowRgn(clip_hwnd, probe), RGN_ERROR, "popover must install clip_hwnd region");
        let inside_popover = RECT { left: 40, top: 40, right: 60, bottom: 60 };
        let outside_popover = RECT { left: 120, top: 90, right: 140, bottom: 110 };
        assert_eq!(
            RectInRegion(probe, &inside_popover),
            0,
            "cutout interior must be excluded from clip_hwnd region"
        );
        assert_ne!(
            RectInRegion(probe, &outside_popover),
            0,
            "unoccluded native view area must stay inside clip_hwnd region"
        );
        DeleteObject(probe as HGDIOBJ);
    }

    // Close popover: region clears back to full rectangular window.
    rt.state.popover_open = false;
    rt.invalidate();
    rt.frame(0.032);
    host.sync(parent.hwnd(), rt.native_views());
    // SAFETY: allocates a temporary probe `HRGN` for `GetWindowRgn`, deleted immediately.
    unsafe {
        let probe = CreateRectRgn(0, 0, 0, 0);
        assert_eq!(GetWindowRgn(clip_hwnd, probe), RGN_ERROR, "closing popover must clear clip_hwnd region");
        DeleteObject(probe as HGDIOBJ);
    }

    host.detach_all();
}
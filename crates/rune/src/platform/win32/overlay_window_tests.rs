#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    CreateWindowExW, DestroyWindow, GetForegroundWindow, GetWindowInfo, SW_SHOWNOACTIVATE,
    SendMessageW, ShowWindow, WINDOWINFO, WM_NCACTIVATE, WM_NCDESTROY, WS_ACTIVECAPTION,
    WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};

use super::{Input, SUBCLASS_ID, subclass, sync_nc_active};
use crate::input::pointer_observer::FollowMode;
use crate::{OverlayInput, OverlayLevel};

const PROBE_SUBCLASS_ID: usize = 0x5255_4e46;

#[derive(Default)]
struct LowerProbe {
    nc_activate_wparams: RefCell<Vec<WPARAM>>,
    nc_activate_lparams: RefCell<Vec<LPARAM>>,
}

impl LowerProbe {
    fn clear(&self) {
        self.nc_activate_wparams.borrow_mut().clear();
        self.nc_activate_lparams.borrow_mut().clear();
    }
}

unsafe extern "system" fn lower_probe_subclass(
    hwnd: HWND,
    msg: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    id: usize,
    data: usize,
) -> LRESULT {
    if msg == WM_NCDESTROY {
        // SAFETY: removes this test probe subclass on destroy and forwards `WM_NCDESTROY`.
        unsafe {
            RemoveWindowSubclass(hwnd, Some(lower_probe_subclass), id);
            return DefSubclassProc(hwnd, msg, wparam, lparam);
        }
    }
    if msg == WM_NCACTIVATE {
        // SAFETY: `data` points to `TestOverlayHwnd::probe` (`Box<LowerProbe>`), which stays live
        // until after `RemoveWindowSubclass` runs in `TestOverlayHwnd::drop`.
        let probe = unsafe { &*(data as *const LowerProbe) };
        probe.nc_activate_wparams.borrow_mut().push(wparam);
        probe.nc_activate_lparams.borrow_mut().push(lparam);
    }
    // SAFETY: forwards every message down to the default window procedure.
    unsafe { DefSubclassProc(hwnd, msg, wparam, lparam) }
}

struct TestOverlayHwnd {
    hwnd: HWND,
    input: Rc<Input>,
    probe: Box<LowerProbe>,
}

impl TestOverlayHwnd {
    fn new() -> Self {
        let class: Vec<u16> = "STATIC\0".encode_utf16().collect();
        // SAFETY: creates a top-level non-activating popup window owned by this thread; destroyed
        // in `Drop`.
        let hwnd = unsafe {
            CreateWindowExW(
                WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
                class.as_ptr(),
                std::ptr::null(),
                WS_POPUP,
                40,
                40,
                200,
                120,
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null_mut(),
                std::ptr::null(),
            )
        };
        assert!(!hwnd.is_null(), "CreateWindowExW failed");

        // Install the lower probe subclass first so `overlay_window::subclass` runs above it
        // (mirroring how `overlay_window::subclass` sits above winit's WndProc).
        let probe = Box::new(LowerProbe::default());
        let probe_data = (&*probe as *const LowerProbe) as usize;
        // SAFETY: `hwnd` is a live window owned by this thread and `probe` outlives the subclass
        // because `Drop` removes the subclass before `probe` drops.
        assert_ne!(
            unsafe {
                SetWindowSubclass(hwnd, Some(lower_probe_subclass), PROBE_SUBCLASS_ID, probe_data)
            },
            0,
            "SetWindowSubclass (lower probe) failed",
        );

        let input = Rc::new(Input {
            hwnd,
            regions: RefCell::default(),
            scale: Cell::new(1.0),
            clicks: RefCell::default(),
            captured: Cell::new(false),
            visible: Cell::new(false),
            input: Cell::new(OverlayInput::None),
            follow: Cell::new(FollowMode::None),
            level: OverlayLevel::Status,
            fading: Cell::new(false),
            backdrop_active: Cell::new(false),
        });
        let input_data = Rc::into_raw(input.clone()) as usize;
        // SAFETY: `input_data` is reclaimed exactly once, either by `Drop` or by `WM_NCDESTROY`
        // in `overlay_window::subclass`, whichever succeeds in removing the subclass.
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, input_data) } == 0 {
            // SAFETY: `SetWindowSubclass` failed so no subclass took ownership of `input_data`.
            unsafe {
                drop(Rc::from_raw(input_data as *const Input));
                RemoveWindowSubclass(hwnd, Some(lower_probe_subclass), PROBE_SUBCLASS_ID);
                DestroyWindow(hwnd);
            }
            panic!("SetWindowSubclass (overlay_window) failed");
        }

        // SAFETY: shows the popup without activating it on this thread.
        unsafe {
            ShowWindow(hwnd, SW_SHOWNOACTIVATE);
        }
        input.visible.set(true);

        Self { hwnd, input, probe }
    }
}

impl Drop for TestOverlayHwnd {
    fn drop(&mut self) {
        // SAFETY: removes both subclasses (reclaiming the `Rc` owned by `overlay_window::subclass`
        // if still attached) and destroys the test window owned by this thread.
        unsafe {
            if RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(Rc::as_ptr(&self.input)));
            }
            RemoveWindowSubclass(self.hwnd, Some(lower_probe_subclass), PROBE_SUBCLASS_ID);
            DestroyWindow(self.hwnd);
        }
    }
}

fn has_active_caption(hwnd: HWND) -> bool {
    // SAFETY: `WINDOWINFO` is a plain Win32 C struct whose `cbSize` is initialized before calling
    // `GetWindowInfo` on a live `hwnd` owned by this thread.
    unsafe {
        let mut info: WINDOWINFO = std::mem::zeroed();
        info.cbSize = size_of::<WINDOWINFO>() as u32;
        assert_ne!(GetWindowInfo(hwnd, &mut info), 0, "GetWindowInfo failed");
        (info.dwWindowStatus & WS_ACTIVECAPTION) != 0
    }
}

#[test]
fn backdrop_active_tracks_ws_activecaption_without_stealing_focus_or_tricking_winit() {
    let overlay = TestOverlayHwnd::new();

    // 1. A non-activating popup shown with `SW_SHOWNOACTIVATE` starts without `WS_ACTIVECAPTION`.
    assert!(
        !has_active_caption(overlay.hwnd),
        "newly shown non-activating overlay must not start with WS_ACTIVECAPTION",
    );
    // SAFETY: `GetActiveWindow` is thread-safe.
    assert_ne!(
        unsafe { GetActiveWindow() },
        overlay.hwnd,
        "non-activating overlay must not be the active window",
    );

    // 2. Enabling `backdrop_active` asserts `WS_ACTIVECAPTION` directly via `DefWindowProcW`
    // without changing foreground/active window and without notifying the lower subclass (winit).
    overlay.probe.clear();
    // SAFETY: `GetForegroundWindow` is safe on any thread.
    let fg_before = unsafe { GetForegroundWindow() };
    overlay.input.backdrop_active.set(true);
    // SAFETY: `overlay.hwnd` is a live visible window owned by this thread.
    unsafe { sync_nc_active(overlay.hwnd, true) };

    assert!(
        has_active_caption(overlay.hwnd),
        "enabling backdrop_active must set WS_ACTIVECAPTION for DWM live backdrop rendering",
    );
    // SAFETY: read-only Win32 focus/activation queries.
    unsafe {
        assert_eq!(
            GetForegroundWindow(),
            fg_before,
            "sync_nc_active(true) must not steal foreground focus",
        );
        assert_ne!(
            GetActiveWindow(),
            overlay.hwnd,
            "sync_nc_active(true) must not activate the overlay window",
        );
    }
    assert!(
        overlay.probe.nc_activate_wparams.borrow().is_empty(),
        "sync_nc_active(true) must call DefWindowProcW directly without routing through winit",
    );

    // 3. Delivering `WM_NCACTIVATE(wparam = 0)` while `backdrop_active == true` lets the lower
    // subclass (winit) observe genuine `wparam == 0` with `lparam == -1`, re-asserts
    // `WS_ACTIVECAPTION`, and returns `1` (TRUE) so Win32 never blocks another window's activation.
    overlay.probe.clear();
    // SAFETY: synchronous message delivery to a live window owned by this thread.
    let ret = unsafe { SendMessageW(overlay.hwnd, WM_NCACTIVATE, 0, 0) };
    assert_eq!(
        ret, 1,
        "WM_NCACTIVATE while backdrop_active must return 1 (TRUE)",
    );
    assert_eq!(
        *overlay.probe.nc_activate_wparams.borrow(),
        vec![0],
        "lower subclass (winit) must observe genuine wparam == 0",
    );
    assert_eq!(
        *overlay.probe.nc_activate_lparams.borrow(),
        vec![-1],
        "lower subclass must receive lparam == -1 to avoid painting classic chrome",
    );
    assert!(
        has_active_caption(overlay.hwnd),
        "WS_ACTIVECAPTION must stay asserted after WM_NCACTIVATE(0) while backdrop_active is true",
    );

    // 4. Disabling `backdrop_active` clears `WS_ACTIVECAPTION` directly via `DefWindowProcW` when
    // the overlay is not genuinely the active window.
    overlay.probe.clear();
    overlay.input.backdrop_active.set(false);
    // SAFETY: `overlay.hwnd` is a live visible window owned by this thread.
    unsafe { sync_nc_active(overlay.hwnd, false) };
    assert!(
        !has_active_caption(overlay.hwnd),
        "disabling backdrop_active must clear WS_ACTIVECAPTION when the overlay is inactive",
    );
    assert!(
        overlay.probe.nc_activate_wparams.borrow().is_empty(),
        "sync_nc_active(false) must bypass the lower subclass (winit)",
    );
}
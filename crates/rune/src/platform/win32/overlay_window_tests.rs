#![allow(unsafe_code)]

use std::cell::{Cell, RefCell};
use std::rc::Rc;

use windows_sys::Win32::Foundation::{HWND, LPARAM, WPARAM};
use windows_sys::Win32::UI::Input::KeyboardAndMouse::GetActiveWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DestroyWindow, GetForegroundWindow, GetWindowInfo, SW_SHOWNOACTIVATE, SendMessageW, ShowWindow,
    WINDOWINFO, WM_NCACTIVATE, WS_ACTIVECAPTION, WS_EX_NOACTIVATE, WS_EX_TOOLWINDOW, WS_POPUP,
};
use winit::platform::windows::{
    Win32ChromeHook, Win32Next, create_standalone_hwnd, set_hwnd_chrome_hook, set_hwnd_overlay_hook,
};

use super::{Input, OverlayHook, sync_nc_active};
use crate::input::pointer_observer::FollowMode;
use crate::{OverlayInput, OverlayLevel};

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

struct LowerProbeHook(Rc<LowerProbe>);

impl Win32ChromeHook for LowerProbeHook {
    fn around_message(
        &self,
        _hwnd: isize,
        msg: u32,
        wparam: usize,
        lparam: isize,
        next: &mut Win32Next<'_>,
    ) -> isize {
        if msg == WM_NCACTIVATE {
            self.0.nc_activate_wparams.borrow_mut().push(wparam);
            self.0.nc_activate_lparams.borrow_mut().push(lparam);
        }
        next.call()
    }
}

struct TestOverlayHwnd {
    hwnd: HWND,
    input: Rc<Input>,
    probe: Rc<LowerProbe>,
}

impl TestOverlayHwnd {
    fn new() -> Self {
        let raw = create_standalone_hwnd(
            WS_POPUP,
            WS_EX_TOOLWINDOW | WS_EX_NOACTIVATE,
            [40, 40, 200, 120],
            false,
        )
        .expect("create_standalone_hwnd failed");
        let hwnd = raw as HWND;

        let probe = Rc::new(LowerProbe::default());
        assert!(set_hwnd_chrome_hook(raw, Some(Rc::new(LowerProbeHook(Rc::clone(&probe))))));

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
            destroyed: Cell::new(false),
        });
        assert!(set_hwnd_overlay_hook(raw, Some(Rc::new(OverlayHook(Rc::clone(&input))))));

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
        // SAFETY: destroys the test window owned by this thread (`WM_NCDESTROY` tears down hooks).
        unsafe {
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
        "sync_nc_active(true) must call DefWindowProcW directly without routing through RuneWndProc",
    );

    overlay.probe.clear();
    // SAFETY: synchronous message delivery to a live window owned by this thread.
    let ret = unsafe { SendMessageW(overlay.hwnd, WM_NCACTIVATE, 0, 0) };
    assert_eq!(ret, 1, "WM_NCACTIVATE while backdrop_active must return 1 (TRUE)");
    assert_eq!(
        *overlay.probe.nc_activate_wparams.borrow(),
        vec![0],
        "lower hook must observe genuine wparam == 0",
    );
    assert_eq!(
        *overlay.probe.nc_activate_lparams.borrow(),
        vec![-1],
        "lower hook must receive lparam == -1 to avoid painting classic chrome",
    );
    assert!(
        has_active_caption(overlay.hwnd),
        "WS_ACTIVECAPTION must stay asserted after WM_NCACTIVATE(0) while backdrop_active is true",
    );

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
        "sync_nc_active(false) must bypass RuneWndProc",
    );
}
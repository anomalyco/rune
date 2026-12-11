//! Windows COM STA backend for [`super`] (`IFrameworkInputPane`, `IFrameworkInputPaneHandler`,
//! and `ITipInvocation` / `CLSID_UIHostNoLaunch`). Isolated as a leaf FFI module so
//! `input_pane.rs` stays free of `unsafe`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use windows::Win32::Foundation::{HWND as WinHwnd, RECT as WinRect, RPC_E_CHANGED_MODE};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_HANDLER, CLSCTX_INPROC_SERVER, CLSCTX_LOCAL_SERVER, COINIT_APARTMENTTHREADED,
    COINIT_DISABLE_OLE1DDE, CoCreateInstance, CoInitializeEx, CoUninitialize,
};
use windows::Win32::UI::Shell::{
    FrameworkInputPane, IFrameworkInputPane, IFrameworkInputPaneHandler,
    IFrameworkInputPaneHandler_Impl,
};
use windows::core::{BOOL, GUID, HRESULT, IUnknown, IUnknown_Vtbl, Interface, implement};
use windows_sys::Win32::Foundation::{HWND, POINT, RECT};
use windows_sys::Win32::Graphics::Gdi::ClientToScreen;
use windows_sys::Win32::UI::HiDpi::GetDpiForWindow;
use windows_sys::Win32::UI::WindowsAndMessaging::{GetClientRect, IsIconic, IsWindow};

use super::{
    ComApartmentState, ComInit, Effect, Event, RPC_E_CHANGED_MODE_HR, ScreenRect, State,
    classify_com_init_hr, dpi_to_scale, run_com_guarded, step,
};

const _: () = assert!(RPC_E_CHANGED_MODE_HR == RPC_E_CHANGED_MODE.0);

/// `CLSID_UIHostNoLaunch` (`{4CE576FA-83DC-4F88-951C-9D0782B4E376}`): out-of-process COM server
/// hosted by `TabTip` / `TextInputHost` implementing `ITipInvocation`.
const CLSID_UI_HOST_NO_LAUNCH: GUID = GUID::from_u128(0x4ce576fa_83dc_4f88_951c_9d0782b4e376);

/// Manual `ITipInvocation` COM wrapper (`{37c994e7-432b-4834-a2f7-dce1f13b834b}` from
/// `tipinvocation.h`) with explicit `unsafe` blocks for Rust 2024 `unsafe_op_in_unsafe_fn`.
#[repr(transparent)]
#[derive(Clone)]
struct ITipInvocation(IUnknown);

#[repr(C)]
struct ITipInvocationVtbl {
    base__: IUnknown_Vtbl,
    toggle: unsafe extern "system" fn(this: *mut core::ffi::c_void, hwnd: WinHwnd) -> HRESULT,
}

// SAFETY: `ITipInvocation` is `#[repr(transparent)]` over `IUnknown` and its vtable begins with
// `IUnknown_Vtbl` followed by `Toggle(HWND) -> HRESULT` matching `{37c994e7-432b-4834-a2f7-dce1f13b834b}`.
unsafe impl Interface for ITipInvocation {
    type Vtable = ITipInvocationVtbl;
    const IID: GUID = GUID::from_u128(0x37c994e7_432b_4834_a2f7-dce1f13b834b);
}

impl ITipInvocation {
    unsafe fn toggle(&self, hwnd: WinHwnd) -> windows::core::Result<()> {
        // SAFETY: `self` is a live STA `ITipInvocation` interface pointer whose vtable exposes
        // `Toggle(HWND) -> HRESULT`.
        unsafe { (Interface::vtable(self).toggle)(Interface::as_raw(self), hwnd).ok() }
    }
}

/// RAII STA apartment guard. Declared LAST in [`ComObjects`] so every COM interface pointer
/// releases strictly before `CoUninitialize`.
struct ComApartment(ComApartmentState);

impl ComApartment {
    fn enter() -> Option<Self> {
        // SAFETY: enters COM STA on this UI thread without legacy OLE1 DDE; every `S_OK` or
        // `S_FALSE` return is balanced exactly once in `Drop`.
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) };
        match classify_com_init_hr(hr.0) {
            ComInit::NeedsUninit => Some(Self(ComApartmentState::initialized())),
            ComInit::WrongApartment | ComInit::Failed => None,
        }
    }
}

impl Drop for ComApartment {
    fn drop(&mut self) {
        if self.0.take_uninit() {
            // SAFETY: balances the matching `S_OK`/`S_FALSE` `CoInitializeEx` on this thread
            // after all sibling COM pointers have dropped.
            unsafe { CoUninitialize() };
        }
    }
}

/// Cloned STA COM interface paired with an [`Rc<ComApartment>`] guard so `value` drops strictly
/// before `_apartment` can run `CoUninitialize`.
struct ApartmentGuard<T> {
    value: T,
    _apartment: Rc<ComApartment>,
}

/// Owned COM objects for one window's `IFrameworkInputPane` registration. Field order guarantees
/// `pane` drops strictly before `apartment`.
struct ComObjects {
    cookie: Option<u32>,
    pane: IFrameworkInputPane,
    apartment: Rc<ComApartment>,
}

impl ComObjects {
    fn guard<T>(&self, value: T) -> ApartmentGuard<T> {
        ApartmentGuard {
            value,
            _apartment: Rc::clone(&self.apartment),
        }
    }
}

impl Drop for ComObjects {
    fn drop(&mut self) {
        if let Some(cookie) = self.cookie.take() {
            // SAFETY: `pane` is a live STA `IFrameworkInputPane` on this UI thread; `cookie` was
            // returned by `AdviseWithHWND` on this same object.
            unsafe {
                self.pane.Unadvise(cookie).ok();
            }
        }
    }
}

struct Shared {
    hwnd: HWND,
    state: State,
    wake_pending: bool,
    com: Option<ComObjects>,
}

fn screen_rect_from_win(rect: WinRect) -> ScreenRect {
    ScreenRect::new(rect.left, rect.top, rect.right, rect.bottom)
}

#[implement(IFrameworkInputPaneHandler)]
struct Handler {
    shared: Weak<RefCell<Shared>>,
}

impl IFrameworkInputPaneHandler_Impl for Handler_Impl {
    fn Showing(
        &self,
        prcinputpanescreenlocation: *const WinRect,
        _fensurefocusedelementinview: BOOL,
    ) -> windows::core::Result<()> {
        let _ok = run_com_guarded(|| {
            let rect = if prcinputpanescreenlocation.is_null() {
                ScreenRect::EMPTY
            } else {
                // SAFETY: Windows passes a valid `RECT` pointer for the duration of `Showing`
                // when non-null.
                screen_rect_from_win(unsafe { *prcinputpanescreenlocation })
            };
            let Some(shared) = self.shared.upgrade() else {
                return;
            };
            let wake_hwnd = {
                let Ok(mut s) = shared.try_borrow_mut() else {
                    return;
                };
                let mut wake = false;
                for effect in step(&mut s.state, Event::Showing(rect)) {
                    if effect == Effect::RequestWake {
                        wake = true;
                    }
                }
                if wake {
                    s.wake_pending = true;
                    Some(s.hwnd)
                } else {
                    None
                }
            };
            if let Some(hwnd) = wake_hwnd
                && crate::platform::win32::is_live_hwnd(hwnd)
            {
                crate::platform::win32::paint_wake::request_internal_paint(hwnd);
            }
        });
        Ok(())
    }

    fn Hiding(&self, _fensurefocusedelementinview: BOOL) -> windows::core::Result<()> {
        let _ok = run_com_guarded(|| {
            let Some(shared) = self.shared.upgrade() else {
                return;
            };
            let wake_hwnd = {
                let Ok(mut s) = shared.try_borrow_mut() else {
                    return;
                };
                let mut wake = false;
                for effect in step(&mut s.state, Event::Hiding) {
                    if effect == Effect::RequestWake {
                        wake = true;
                    }
                }
                if wake {
                    s.wake_pending = true;
                    Some(s.hwnd)
                } else {
                    None
                }
            };
            if let Some(hwnd) = wake_hwnd
                && crate::platform::win32::is_live_hwnd(hwnd)
            {
                crate::platform::win32::paint_wake::request_internal_paint(hwnd);
            }
        });
        Ok(())
    }
}

fn query_client_rect_and_scale(hwnd: HWND, fallback_scale: f32) -> (ScreenRect, f32) {
    // SAFETY: read-only Win32 queries on a window handle owned by this UI thread.
    unsafe {
        if hwnd.is_null() || IsWindow(hwnd) == 0 || IsIconic(hwnd) != 0 {
            return (ScreenRect::EMPTY, dpi_to_scale(0, fallback_scale));
        }
        let mut client = RECT {
            left: 0,
            top: 0,
            right: 0,
            bottom: 0,
        };
        if GetClientRect(hwnd, &mut client) == 0 {
            return (ScreenRect::EMPTY, dpi_to_scale(0, fallback_scale));
        }
        let mut top_left = POINT {
            x: client.left,
            y: client.top,
        };
        let mut bottom_right = POINT {
            x: client.right,
            y: client.bottom,
        };
        if ClientToScreen(hwnd, &mut top_left) == 0 || ClientToScreen(hwnd, &mut bottom_right) == 0
        {
            return (ScreenRect::EMPTY, dpi_to_scale(0, fallback_scale));
        }
        let dpi = GetDpiForWindow(hwnd);
        (
            ScreenRect::from_corners((top_left.x, top_left.y), (bottom_right.x, bottom_right.y)),
            dpi_to_scale(dpi, fallback_scale),
        )
    }
}

fn toggle_pane_com(hwnd: HWND, apartment: Rc<ComApartment>) -> bool {
    if !crate::platform::win32::is_live_hwnd(hwnd) {
        return false;
    }
    // SAFETY: `apartment` keeps this thread's STA initialized past `tip`'s `Release`;
    // `CLSID_UI_HOST_NO_LAUNCH` is an out-of-process LocalServer32 / in-proc handler server.
    let tip: Option<ApartmentGuard<ITipInvocation>> = unsafe {
        CoCreateInstance::<_, ITipInvocation>(
            &CLSID_UI_HOST_NO_LAUNCH,
            None,
            CLSCTX_INPROC_HANDLER | CLSCTX_LOCAL_SERVER,
        )
        .ok()
        .map(|value| ApartmentGuard {
            value,
            _apartment: apartment,
        })
    };
    let Some(tip) = tip else {
        return false;
    };
    // SAFETY: `tip.value` is a live STA `ITipInvocation` pointer and `hwnd` is verified live.
    unsafe { tip.value.toggle(WinHwnd(hwnd)).is_ok() }
}

/// Per-window RAII observer for Windows `IFrameworkInputPane` and touch-keyboard invocation via
/// `ITipInvocation`. Unadvises its COM handler and drops all COM pointers before `CoUninitialize`
/// on `Drop`.
pub(crate) struct InputPane {
    shared: Rc<RefCell<Shared>>,
}

impl InputPane {
    /// Registers an `IFrameworkInputPaneHandler` for `window`'s `HWND`, returning `None` cleanly
    /// on SKUs, Wine, headless environments, or non-STA threads where `IFrameworkInputPane` is
    /// unavailable.
    pub(crate) fn install(window: &winit::window::Window) -> Option<Self> {
        let hwnd = crate::platform::win32::hwnd(window)?;
        if !crate::platform::win32::is_live_hwnd(hwnd) {
            return None;
        }
        let apartment = Rc::new(ComApartment::enter()?);
        let shared = Rc::new(RefCell::new(Shared {
            hwnd,
            state: State::default(),
            wake_pending: false,
            com: None,
        }));

        // SAFETY: `apartment` keeps STA alive across `CoCreateInstance`, `AdviseWithHWND`, and
        // any early `?` rollback (since `pane` drops before `apartment`).
        let (com, initial_rect) = unsafe {
            let pane: IFrameworkInputPane =
                CoCreateInstance(&FrameworkInputPane, None, CLSCTX_INPROC_SERVER).ok()?;
            let handler: IFrameworkInputPaneHandler = Handler {
                shared: Rc::downgrade(&shared),
            }
            .into();
            let cookie = pane.AdviseWithHWND(WinHwnd(hwnd), &handler).ok()?;
            let initial_rect = pane.Location().ok().map(screen_rect_from_win);
            (
                ComObjects {
                    cookie: Some(cookie),
                    pane,
                    apartment,
                },
                initial_rect,
            )
        };

        let mut request_wake = false;
        {
            let mut s = shared.borrow_mut();
            s.com = Some(com);
            if let Some(rect) = initial_rect
                && !rect.is_empty()
            {
                for effect in step(&mut s.state, Event::Showing(rect)) {
                    if effect == Effect::RequestWake {
                        request_wake = true;
                        s.wake_pending = true;
                    }
                }
            }
        }
        if request_wake && crate::platform::win32::is_live_hwnd(hwnd) {
            crate::platform::win32::paint_wake::request_internal_paint(hwnd);
        }
        Some(Self { shared })
    }

    /// Takes the one-shot wake flag raised when `Showing` or `Hiding` arrived asynchronously.
    pub(crate) fn take_wake(&self) -> bool {
        let Ok(mut s) = self.shared.try_borrow_mut() else {
            return false;
        };
        std::mem::take(&mut s.wake_pending)
    }

    /// Recomputes the current bottom `keyboard_inset` in logical points for `window`.
    /// Fast-paths to `0.0` with zero Win32 queries when the pane is hidden and no wake is pending.
    pub(crate) fn refresh_inset(&self, window: &winit::window::Window) -> f32 {
        let (hwnd, needs_query) = {
            let Ok(mut s) = self.shared.try_borrow_mut() else {
                return 0.0;
            };
            let was_pending = std::mem::take(&mut s.wake_pending);
            if !was_pending && !s.state.tracks_overlap() {
                return 0.0;
            }
            (s.hwnd, s.state.tracks_overlap())
        };
        if !needs_query {
            return 0.0;
        }
        let (client, dpi_scale) = query_client_rect_and_scale(hwnd, window.scale_factor() as f32);
        let Ok(mut s) = self.shared.try_borrow_mut() else {
            return 0.0;
        };
        for _effect in step(&mut s.state, Event::SyncGeometry { client, dpi_scale }) {}
        s.state.inset
    }

    /// Synchronizes editable focus and touch-tap intent with `ITipInvocation`, returning
    /// `Some(inset)` if a live `Location()` probe updated the cached inset.
    pub(crate) fn sync_focus(
        &self,
        window: &winit::window::Window,
        window_focused: bool,
        editable: bool,
        field_tap: bool,
    ) -> Option<f32> {
        let (hwnd, pane_guard) = {
            let Ok(s) = self.shared.try_borrow() else {
                return None;
            };
            let guard = if s
                .state
                .needs_live_location_probe(window_focused, editable, field_tap)
            {
                s.com.as_ref().map(|c| c.guard(c.pane.clone()))
            } else {
                None
            };
            (s.hwnd, guard)
        };

        let live_pane_rect = pane_guard.as_ref().map(|guard| {
            // SAFETY: live STA `IFrameworkInputPane` on this thread; `RefCell` is not borrowed
            // and `guard` retains `Rc<ComApartment>` past `Release`.
            unsafe { guard.value.Location() }
                .ok()
                .map_or(ScreenRect::EMPTY, screen_rect_from_win)
        });
        drop(pane_guard);

        let (client, dpi_scale) = if live_pane_rect.is_some_and(|r| !r.is_empty()) {
            query_client_rect_and_scale(hwnd, window.scale_factor() as f32)
        } else {
            (ScreenRect::EMPTY, 1.0)
        };

        let (should_toggle, apartment, updated_inset) = {
            let Ok(mut s) = self.shared.try_borrow_mut() else {
                return None;
            };
            let prev_inset = s.state.inset;
            let mut toggle = false;
            for effect in step(
                &mut s.state,
                Event::SyncFocus {
                    window_focused,
                    editable,
                    field_tap,
                    live_pane_rect,
                    client,
                    dpi_scale,
                },
            ) {
                if effect == Effect::TogglePane {
                    toggle = true;
                }
            }
            let apt = if toggle {
                s.com.as_ref().map(|c| Rc::clone(&c.apartment))
            } else {
                None
            };
            let updated = (s.state.inset != prev_inset).then_some(s.state.inset);
            (toggle, apt, updated)
        };

        if should_toggle {
            let ok = apartment.is_some_and(|apt| toggle_pane_com(hwnd, apt));
            if !ok && let Ok(mut s) = self.shared.try_borrow_mut() {
                for _effect in step(&mut s.state, Event::ToggleFailed) {}
            }
        }
        updated_inset
    }

    /// Notes that a key press arrived; suppresses auto-invocation if the touch keyboard is hidden.
    pub(crate) fn note_hardware_key(&self) {
        if let Ok(mut s) = self.shared.try_borrow_mut() {
            for _effect in step(&mut s.state, Event::HardwareKeyPressed) {}
        }
    }

    /// Notes that Windows entered tablet/slate posture, clearing hardware-keyboard suppression.
    pub(crate) fn note_tablet_mode_entered(&self) {
        if let Ok(mut s) = self.shared.try_borrow_mut() {
            for _effect in step(&mut s.state, Event::TabletModeEntered) {}
        }
    }
}

impl Drop for InputPane {
    fn drop(&mut self) {
        let com = self.shared.try_borrow_mut().ok().and_then(|mut s| {
            s.wake_pending = false;
            for _effect in step(&mut s.state, Event::WindowDestroyed) {}
            s.com.take()
        });
        drop(com);
    }
}

/// Per-window lazy/cached slot for [`InputPane`] so unsupported SKUs, Wine, or headless runs fail
/// once and never retry `CoCreateInstance` on subsequent frames or taps.
#[derive(Default)]
pub(crate) enum InputPaneSlot {
    #[default]
    Uninitialized,
    Active(InputPane),
    Unavailable,
}

impl InputPaneSlot {
    /// Installs `InputPane` if not yet attempted; returns whether it is active.
    pub(crate) fn install(&mut self, window: &winit::window::Window) -> bool {
        if matches!(self, Self::Uninitialized) {
            *self = match InputPane::install(window) {
                Some(pane) => Self::Active(pane),
                None => Self::Unavailable,
            };
        }
        matches!(self, Self::Active(_))
    }

    /// Ensures `InputPane` has been initialized and returns it when active.
    pub(crate) fn ensure(&mut self, window: &winit::window::Window) -> Option<&InputPane> {
        let _active = self.install(window);
        self.active()
    }

    /// Returns the active [`InputPane`] without attempting initialization.
    pub(crate) fn active(&self) -> Option<&InputPane> {
        match self {
            Self::Active(pane) => Some(pane),
            Self::Uninitialized | Self::Unavailable => None,
        }
    }

    /// Whether initialization has already been attempted.
    pub(crate) fn is_initialized(&self) -> bool {
        !matches!(self, Self::Uninitialized)
    }

    /// Drops any active [`InputPane`] immediately and prevents re-initialization during teardown.
    pub(crate) fn clear(&mut self) {
        *self = Self::Unavailable;
    }
}

//! Windows COM STA backend for [`super`] (`IDirectManipulationManager`,
//! `IDirectManipulationUpdateManager`, `IDirectManipulationViewport`, and `DM_POINTERHITTEST`
//! subclass). Isolated as a leaf FFI module so `direct_manipulation.rs` stays free of `unsafe`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::rc::{Rc, Weak};

use windows::Win32::Foundation::{HWND as WinHwnd, RECT as WinRect, RPC_E_CHANGED_MODE};
use windows::Win32::Graphics::DirectManipulation::{
    DIRECTMANIPULATION_BUILDING, DIRECTMANIPULATION_CONFIGURATION_INTERACTION,
    DIRECTMANIPULATION_CONFIGURATION_RAILS_X, DIRECTMANIPULATION_CONFIGURATION_RAILS_Y,
    DIRECTMANIPULATION_CONFIGURATION_SCALING,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y, DIRECTMANIPULATION_DISABLED,
    DIRECTMANIPULATION_ENABLED, DIRECTMANIPULATION_INERTIA, DIRECTMANIPULATION_READY,
    DIRECTMANIPULATION_RUNNING, DIRECTMANIPULATION_STATUS, DIRECTMANIPULATION_SUSPENDED,
    DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE, DirectManipulationManager,
    IDirectManipulationContent, IDirectManipulationFrameInfoProvider, IDirectManipulationManager,
    IDirectManipulationPrimaryContent, IDirectManipulationUpdateManager,
    IDirectManipulationViewport, IDirectManipulationViewportEventHandler,
    IDirectManipulationViewportEventHandler_Impl,
};
use windows::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoCreateInstance,
    CoInitializeEx, CoUninitialize,
};
use windows::core::{Ref, implement};
use windows_sys::Win32::Foundation::{HWND, LPARAM, LRESULT, RECT, WPARAM};
use windows_sys::Win32::Graphics::Gdi::InvalidateRect;
use windows_sys::Win32::UI::Shell::{DefSubclassProc, RemoveWindowSubclass, SetWindowSubclass};
use windows_sys::Win32::UI::WindowsAndMessaging::{
    DM_POINTERHITTEST, GetClientRect, PT_TOUCHPAD, WM_NCDESTROY,
};

use super::{
    ComApartmentState, ComInit, Effect, Event, GestureStep, POINTER_TYPE_TOUCHPAD,
    RPC_E_CHANGED_MODE_HR, State, ViewportStatus, classify_com_init_hr, pointer_id_from_wparam,
    run_com_guarded, sanitize_viewport_size, should_claim_pointer_type, step,
};

const SUBCLASS_ID: usize = 0x5255_444d; // "RUDM"
const IDENTITY_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 10.0;
const NO_FRAME_INFO: Option<&IDirectManipulationFrameInfoProvider> = None;

const _: () = assert!(POINTER_TYPE_TOUCHPAD == PT_TOUCHPAD);
const _: () = assert!(RPC_E_CHANGED_MODE_HR == RPC_E_CHANGED_MODE.0);
const _: () = assert!(DIRECTMANIPULATION_BUILDING.0 == 0);
const _: () = assert!(DIRECTMANIPULATION_ENABLED.0 == 1);
const _: () = assert!(DIRECTMANIPULATION_DISABLED.0 == 2);
const _: () = assert!(DIRECTMANIPULATION_RUNNING.0 == 3);
const _: () = assert!(DIRECTMANIPULATION_INERTIA.0 == 4);
const _: () = assert!(DIRECTMANIPULATION_READY.0 == 5);
const _: () = assert!(DIRECTMANIPULATION_SUSPENDED.0 == 6);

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
            // after all sibling COM pointers have been dropped.
            unsafe { CoUninitialize() };
        }
    }
}

/// Owned COM objects for one window's viewport. Field declaration order ensures child interfaces
/// (`content`, `viewport`, `update_manager`, `manager`) release before `_apartment` drops.
struct ComObjects {
    hwnd: WinHwnd,
    cookie: Option<u32>,
    activated: bool,
    enabled: bool,
    content: Option<IDirectManipulationContent>,
    viewport: IDirectManipulationViewport,
    update_manager: IDirectManipulationUpdateManager,
    manager: IDirectManipulationManager,
    _apartment: ComApartment,
}

impl Drop for ComObjects {
    fn drop(&mut self) {
        // SAFETY: all COM pointers belong to this STA UI thread and remain live until the
        // struct fields drop in declaration order after `drop` returns.
        unsafe {
            if self.enabled {
                self.viewport.Stop().ok();
            }
            if let Some(cookie) = self.cookie.take() {
                self.viewport.RemoveEventHandler(cookie).ok();
            }
            if self.enabled {
                self.viewport.Disable().ok();
            }
            self.viewport.Abandon().ok();
            if self.activated {
                self.manager.Deactivate(self.hwnd).ok();
            }
        }
    }
}

struct Shared {
    machine: State,
    pending: Vec<GestureStep>,
    viewport_size: (i32, i32),
    wake_pending: bool,
    com: Option<ComObjects>,
}

impl Shared {
    fn apply_event(&mut self, event: Event) -> bool {
        let mut reset = false;
        for effect in step(&mut self.machine, event) {
            match effect {
                Effect::Emit(s) => self.pending.push(s),
                Effect::ResetViewportTransform => reset = true,
            }
        }
        reset
    }

    fn reset_args(
        &self,
    ) -> Option<(IDirectManipulationViewport, Option<IDirectManipulationContent>, (i32, i32))> {
        let com = self.com.as_ref()?;
        Some((com.viewport.clone(), com.content.clone(), self.viewport_size))
    }
}

fn reset_viewport_transform(
    viewport: &IDirectManipulationViewport,
    content: Option<&IDirectManipulationContent>,
    (w, h): (i32, i32),
) {
    // SAFETY: live STA COM interfaces on this thread; `(w, h)` are strictly positive.
    unsafe {
        if viewport.ZoomToRect(0.0, 0.0, w as f32, h as f32, false).is_err()
            && let Some(content) = content
        {
            content.SyncContentTransform(&IDENTITY_MATRIX).ok();
        }
    }
}

#[implement(IDirectManipulationViewportEventHandler)]
struct EventHandler {
    shared: Weak<RefCell<Shared>>,
}

impl IDirectManipulationViewportEventHandler_Impl for EventHandler_Impl {
    fn OnViewportStatusChanged(
        &self,
        _viewport: Ref<IDirectManipulationViewport>,
        current: DIRECTMANIPULATION_STATUS,
        previous: DIRECTMANIPULATION_STATUS,
    ) -> windows::core::Result<()> {
        let _ok = run_com_guarded(|| {
            let Some(shared) = self.shared.upgrade() else { return };
            let reset = {
                let Ok(mut s) = shared.try_borrow_mut() else { return };
                let needs_reset = s.apply_event(Event::StatusChanged {
                    current: ViewportStatus::from_raw(current.0),
                    previous: ViewportStatus::from_raw(previous.0),
                });
                if needs_reset { s.reset_args() } else { None }
            };
            if let Some((viewport, content, size)) = reset {
                reset_viewport_transform(&viewport, content.as_ref(), size);
            }
        });
        Ok(())
    }

    fn OnViewportUpdated(
        &self,
        _viewport: Ref<IDirectManipulationViewport>,
    ) -> windows::core::Result<()> {
        Ok(())
    }

    fn OnContentUpdated(
        &self,
        _viewport: Ref<IDirectManipulationViewport>,
        content: Ref<IDirectManipulationContent>,
    ) -> windows::core::Result<()> {
        let _ok = run_com_guarded(|| {
            let Some(content) = content.as_ref() else { return };
            let mut matrix = IDENTITY_MATRIX;
            // SAFETY: `content` is a valid STA COM pointer and `matrix` is a 6-float buffer.
            if unsafe { content.GetContentTransform(&mut matrix) }.is_err() {
                return;
            }
            let Some(shared) = self.shared.upgrade() else { return };
            let Ok(mut s) = shared.try_borrow_mut() else { return };
            let _reset = s.apply_event(Event::ContentTransform(matrix));
        });
        Ok(())
    }
}

/// Per-window RAII controller for Windows `IDirectManipulation` Precision Touchpad input.
/// Removes its `DM_POINTERHITTEST` subclass and drops all COM objects before balancing
/// `CoUninitialize` on `Drop` (or earlier on `WM_NCDESTROY`).
pub(crate) struct DirectManipulation {
    hwnd: HWND,
    shared: Rc<RefCell<Shared>>,
}

impl DirectManipulation {
    /// Installs DirectManipulation on `window`, or returns `None` (no subclass installed) on
    /// any COM/API failure so legacy `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` stays active.
    pub(crate) fn install(window: &winit::window::Window) -> Option<Self> {
        let hwnd = crate::platform::win32::hwnd(window)?;
        if hwnd.is_null() {
            return None;
        }
        let win_hwnd = WinHwnd(hwnd);
        let apartment = ComApartment::enter()?;

        let mut client = RECT { left: 0, top: 0, right: 0, bottom: 0 };
        // SAFETY: `hwnd` is a live window owned by this thread; `client` is a local out-param.
        let initial_size = if unsafe { GetClientRect(hwnd, &mut client) } != 0 {
            sanitize_viewport_size(
                client.right.saturating_sub(client.left).max(0) as u32,
                client.bottom.saturating_sub(client.top).max(0) as u32,
            )
        } else {
            sanitize_viewport_size(0, 0)
        };

        let shared = Rc::new(RefCell::new(Shared {
            machine: State::Idle,
            pending: Vec::new(),
            viewport_size: initial_size,
            wake_pending: false,
            com: None,
        }));

        // SAFETY: `apartment` owns this thread's STA ref and is declared ahead of these COM
        // locals (and placed LAST in `ComObjects`), so every early `?` releases all COM objects
        // strictly before `CoUninitialize`.
        let mut com = unsafe {
            let manager: IDirectManipulationManager =
                CoCreateInstance(&DirectManipulationManager, None, CLSCTX_INPROC_SERVER).ok()?;
            let update_manager: IDirectManipulationUpdateManager =
                manager.GetUpdateManager().ok()?;
            let viewport: IDirectManipulationViewport =
                manager.CreateViewport(NO_FRAME_INFO, win_hwnd).ok()?;
            ComObjects {
                hwnd: win_hwnd,
                cookie: None,
                activated: false,
                enabled: false,
                content: None,
                viewport,
                update_manager,
                manager,
                _apartment: apartment,
            }
        };

        // SAFETY: `com` holds live STA DirectManipulation objects; if any step returns `None`,
        // `ComObjects::drop` rolls back cookie, disable, abandon, deactivate, and `CoUninitialize`.
        unsafe {
            let config = DIRECTMANIPULATION_CONFIGURATION_INTERACTION
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y
                | DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA
                | DIRECTMANIPULATION_CONFIGURATION_RAILS_X
                | DIRECTMANIPULATION_CONFIGURATION_RAILS_Y
                | DIRECTMANIPULATION_CONFIGURATION_SCALING;
            com.viewport.ActivateConfiguration(config).ok()?;
            com.viewport
                .SetViewportOptions(DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE)
                .ok()?;

            let handler: IDirectManipulationViewportEventHandler =
                EventHandler { shared: Rc::downgrade(&shared) }.into();
            com.cookie = Some(com.viewport.AddEventHandler(Some(win_hwnd), &handler).ok()?);

            let rect = WinRect { left: 0, top: 0, right: initial_size.0, bottom: initial_size.1 };
            com.viewport.SetViewportRect(&rect).ok()?;

            // Best-effort: widen zoom range so pinching out below 1.0 works cleanly.
            if let Ok(primary) = com.viewport.GetPrimaryContent::<IDirectManipulationPrimaryContent>() {
                primary.SetZoomBoundaries(MIN_ZOOM, MAX_ZOOM).ok();
            }
            com.content = com.viewport.GetPrimaryContent::<IDirectManipulationContent>().ok();

            com.manager.Activate(win_hwnd).ok()?;
            com.activated = true;
            com.viewport.Enable().ok()?;
            com.enabled = true;
            com.update_manager.Update(NO_FRAME_INFO).ok();
        }

        shared.borrow_mut().com = Some(com);

        let data = Rc::into_raw(shared.clone());
        // SAFETY: `data` is reclaimed once, by `Drop` or `WM_NCDESTROY`, whichever removes the subclass.
        if unsafe { SetWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID, data as usize) } == 0 {
            // SAFETY: `SetWindowSubclass` failed, so Windows does not hold `data`.
            drop(unsafe { Rc::from_raw(data) });
            let com = shared.borrow_mut().com.take();
            drop(com);
            return None;
        }
        Some(Self { hwnd, shared })
    }

    /// Whether DirectManipulation is currently armed, running, or coasting and needs a poll.
    pub(crate) fn should_poll(&self) -> bool {
        let Ok(s) = self.shared.try_borrow() else { return false };
        s.com.is_some() && (s.machine.should_poll() || !s.pending.is_empty())
    }

    /// Takes the one-shot wake flag raised when `DM_POINTERHITTEST` claimed a touchpad contact.
    pub(crate) fn take_wake(&self) -> bool {
        let Ok(mut s) = self.shared.try_borrow_mut() else { return false };
        std::mem::replace(&mut s.wake_pending, false)
    }

    /// Drives `IDirectManipulationUpdateManager::Update(None)` and returns `(steps, keep_polling)`.
    pub(crate) fn poll(&self) -> (Vec<GestureStep>, bool) {
        let update_manager = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return (Vec::new(), false) };
            s.wake_pending = false;
            s.com.as_ref().map(|c| c.update_manager.clone())
        };
        if let Some(update_manager) = update_manager {
            // SAFETY: live STA COM pointer on this thread; `RefCell` borrow was dropped above.
            unsafe { update_manager.Update(NO_FRAME_INFO).ok(); }
        }
        let Ok(mut s) = self.shared.try_borrow_mut() else { return (Vec::new(), false) };
        let _reset = s.apply_event(Event::PollTick);
        let steps = std::mem::take(&mut s.pending);
        let keep_polling = s.com.is_some() && s.machine.should_poll();
        (steps, keep_polling)
    }

    /// Updates the DirectManipulation viewport rect after a non-zero window resize.
    pub(crate) fn resize(&self, width: u32, height: u32) {
        let size = sanitize_viewport_size(width, height);
        let viewport = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return };
            if s.viewport_size == size { return; }
            s.viewport_size = size;
            s.com.as_ref().map(|c| c.viewport.clone())
        };
        if let Some(viewport) = viewport {
            let rect = WinRect { left: 0, top: 0, right: size.0, bottom: size.1 };
            // SAFETY: live STA COM viewport and strictly positive local `RECT`.
            unsafe { viewport.SetViewportRect(&rect).ok(); }
        }
    }

    /// Stops any active manipulation and returns queued + cancelled `Ended` steps.
    pub(crate) fn cancel(&self) -> Vec<GestureStep> {
        let (viewport, steps) = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return Vec::new() };
            s.wake_pending = false;
            let _reset = s.apply_event(Event::Cancel);
            let vp = s.com.as_ref().map(|c| c.viewport.clone());
            (vp, std::mem::take(&mut s.pending))
        };
        if let Some(viewport) = viewport {
            // SAFETY: live STA COM viewport on this thread.
            unsafe { viewport.Stop().ok(); }
        }
        steps
    }
}

impl Drop for DirectManipulation {
    fn drop(&mut self) {
        // SAFETY: removes the subclass on the owning UI thread; if still installed, reclaims
        // the `Rc` reference handed to `SetWindowSubclass`.
        unsafe {
            if RemoveWindowSubclass(self.hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                drop(Rc::from_raw(Rc::as_ptr(&self.shared)));
            }
        }
        let com = self.shared.try_borrow_mut().ok().and_then(|mut s| {
            s.wake_pending = false;
            let _reset = s.apply_event(Event::Cancel);
            s.pending.clear();
            s.com.take()
        });
        drop(com);
    }
}

unsafe extern "system" fn subclass(
    hwnd: HWND,
    message: u32,
    wparam: WPARAM,
    lparam: LPARAM,
    _: usize,
    data: usize,
) -> LRESULT {
    let ptr = data as *const RefCell<Shared>;
    if message == WM_NCDESTROY {
        // SAFETY: removes this subclass; if still installed, drops COM while `hwnd` exits
        // and reclaims the `Rc` reference handed to `SetWindowSubclass`.
        unsafe {
            if RemoveWindowSubclass(hwnd, Some(subclass), SUBCLASS_ID) != 0 {
                let shared = Rc::from_raw(ptr);
                let com = shared.try_borrow_mut().ok().and_then(|mut s| {
                    s.wake_pending = false;
                    s.pending.clear();
                    s.com.take()
                });
                drop(com);
                drop(shared);
            }
            return DefSubclassProc(hwnd, message, wparam, lparam);
        }
    }

    if message == DM_POINTERHITTEST {
        let pointer_id = pointer_id_from_wparam(wparam);
        let pointer_type = crate::platform::win32::touch_input::query_pointer_type(pointer_id);
        if should_claim_pointer_type(pointer_type) {
            // SAFETY: `ptr` is the live `Rc<RefCell<Shared>>` owned by this subclass until removal.
            let shared: Rc<RefCell<Shared>> = unsafe {
                Rc::increment_strong_count(ptr);
                Rc::from_raw(ptr)
            };
            let viewport =
                shared.try_borrow().ok().and_then(|s| s.com.as_ref().map(|c| c.viewport.clone()));
            if let Some(viewport) = viewport {
                // SAFETY: live STA COM viewport; `pointer_id` came from `DM_POINTERHITTEST`.
                if unsafe { viewport.SetContact(pointer_id) }.is_ok() {
                    if let Ok(mut s) = shared.try_borrow_mut() {
                        let _reset = s.apply_event(Event::ContactClaimed);
                        s.wake_pending = true;
                    }
                    // SAFETY: `hwnd` is a live window on this thread; wakes loop for first poll.
                    unsafe { InvalidateRect(hwnd, std::ptr::null(), 0); }
                    return 0;
                }
            }
        }
    }

    // SAFETY: forwards unhandled messages to the next procedure in this window's subclass chain.
    unsafe { DefSubclassProc(hwnd, message, wparam, lparam) }
}

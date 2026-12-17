//! Windows COM STA backend for [`super`] (`IDirectManipulationManager`,
//! `IDirectManipulationUpdateManager`, `IDirectManipulationViewport`, and `DM_POINTERHITTEST`
//! subclass). Isolated as a leaf FFI module so `direct_manipulation.rs` stays free of `unsafe`.

#![allow(unsafe_code)]

use std::cell::RefCell;
use std::ffi::c_void;
use std::marker::PhantomData;
use std::mem::{offset_of, size_of};
use std::ptr;
use std::rc::{Rc, Weak};
use std::sync::atomic::AtomicU32;

use rune_core::com::{
    ComInterface, ComPtr, ComServer, Guid, HResult, base_from_slot, co_create, ffi_guard,
    iunknown_vtbl_for_slot,
};
use rune_win32::Win32::Foundation::{HWND, RECT, RPC_E_CHANGED_MODE};
use rune_win32::Win32::System::Com::{
    CLSCTX_INPROC_SERVER, COINIT_APARTMENTTHREADED, COINIT_DISABLE_OLE1DDE, CoInitializeEx,
    CoUninitialize,
};
use rune_win32::Win32::UI::WindowsAndMessaging::{GetClientRect, PT_TOUCHPAD};
use winit::platform::windows::{
    Win32DirectManipulationHook, Win32HookOutcome, WindowExtWindows,
    set_hwnd_direct_manipulation_hook,
};

use super::{
    ComApartmentState, ComInit, Effect, Event, GestureStep, InteractionType, POINTER_TYPE_TOUCHPAD,
    RPC_E_CHANGED_MODE_HR, State, ViewportStatus, classify_com_init_hr, pointer_id_from_wparam,
    run_com_guarded, sanitize_viewport_size, should_claim_pointer_type, step,
};
use crate::platform::win32::win_com::dmanip::{
    CLSID_DIRECT_MANIPULATION_MANAGER, DIRECTMANIPULATION_CONFIGURATION_INTERACTION,
    DIRECTMANIPULATION_CONFIGURATION_RAILS_X, DIRECTMANIPULATION_CONFIGURATION_RAILS_Y,
    DIRECTMANIPULATION_CONFIGURATION_SCALING,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_INERTIA,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_X,
    DIRECTMANIPULATION_CONFIGURATION_TRANSLATION_Y,
    DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE, IDirectManipulationContent,
    IDirectManipulationInteractionEventHandler, IDirectManipulationInteractionEventHandlerVtbl,
    IDirectManipulationManager, IDirectManipulationPrimaryContent,
    IDirectManipulationUpdateManager, IDirectManipulationViewport,
    IDirectManipulationViewportEventHandler, IDirectManipulationViewportEventHandlerVtbl,
};
use crate::platform::win32::win_com::take_out_ptr;

const IDENTITY_MATRIX: [f32; 6] = [1.0, 0.0, 0.0, 1.0, 0.0, 0.0];
const MIN_ZOOM: f32 = 0.1;
const MAX_ZOOM: f32 = 10.0;

const _: () = assert!(POINTER_TYPE_TOUCHPAD == PT_TOUCHPAD);
const _: () = assert!(RPC_E_CHANGED_MODE_HR == RPC_E_CHANGED_MODE);

/// Thread-bound `!Send + !Sync` RAII STA apartment guard. Declared LAST in [`ComObjects`] so every
/// COM interface pointer releases strictly before `CoUninitialize`.
#[doc(hidden)] pub struct ComApartment(ComApartmentState, PhantomData<*const ()>);

impl ComApartment {
    fn enter() -> Option<Self> {
        // SAFETY: enters COM STA on this UI thread without legacy OLE1 DDE; every `S_OK` or
        // `S_FALSE` return is balanced exactly once in `Drop`.
        let hr = unsafe {
            CoInitializeEx(ptr::null(), (COINIT_APARTMENTTHREADED | COINIT_DISABLE_OLE1DDE) as u32)
        };
        match classify_com_init_hr(hr) {
            ComInit::NeedsUninit => Some(Self(ComApartmentState::initialized(), PhantomData)),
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

/// Cloned STA COM interface paired with an [`Rc<ComApartment>`] guard.
struct ApartmentGuard<T> {
    value: T,
    _apartment: Rc<ComApartment>,
}

/// Owned arguments for `reset_viewport_transform`. Field order releases `content` and
/// `viewport` strictly before `_apartment`.
struct ResetArgs {
    content: Option<ComPtr<IDirectManipulationContent>>,
    viewport: ComPtr<IDirectManipulationViewport>,
    size: (i32, i32),
    _apartment: Rc<ComApartment>,
}

/// Owned COM objects for one window's viewport. Field declaration order ensures child interfaces
/// (`content`, `viewport`, `update_manager`, `manager`) release before `apartment` drops.
#[doc(hidden)] pub struct ComObjects {
    hwnd: HWND,
    cookie: Option<u32>,
    activated: bool,
    enabled: bool,
    content: Option<ComPtr<IDirectManipulationContent>>,
    viewport: ComPtr<IDirectManipulationViewport>,
    update_manager: ComPtr<IDirectManipulationUpdateManager>,
    manager: ComPtr<IDirectManipulationManager>,
    apartment: Rc<ComApartment>,
}

impl ComObjects {
    fn guard<T>(&self, value: T) -> ApartmentGuard<T> {
        ApartmentGuard { value, _apartment: Rc::clone(&self.apartment) }
    }
}

impl Drop for ComObjects {
    fn drop(&mut self) {
        // SAFETY: all COM pointers belong to this STA UI thread and remain live until the
        // struct fields drop in declaration order after `drop` returns.
        unsafe {
            if self.enabled {
                let _ = (self.viewport.vtbl().Stop)(self.viewport.as_raw());
            }
            if let Some(cookie) = self.cookie.take() {
                let _ = (self.viewport.vtbl().RemoveEventHandler)(self.viewport.as_raw(), cookie);
            }
            if self.enabled {
                let _ = (self.viewport.vtbl().Disable)(self.viewport.as_raw());
            }
            let _ = (self.viewport.vtbl().Abandon)(self.viewport.as_raw());
            if self.activated {
                let _ = (self.manager.vtbl().Deactivate)(self.manager.as_raw(), self.hwnd);
            }
        }
    }
}

#[doc(hidden)] pub struct Shared {
    machine: State,
    pending: Vec<GestureStep>,
    viewport_size: (i32, i32),
    wake_pending: bool,
    hook_installed: bool,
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

    fn reset_args(&self) -> Option<ResetArgs> {
        let com = self.com.as_ref()?;
        Some(ResetArgs {
            content: com.content.clone(),
            viewport: com.viewport.clone(),
            size: self.viewport_size,
            _apartment: Rc::clone(&com.apartment),
        })
    }
}

fn reset_viewport_transform(
    viewport: &ComPtr<IDirectManipulationViewport>,
    content: Option<&ComPtr<IDirectManipulationContent>>,
    (w, h): (i32, i32),
) {
    // SAFETY: live STA COM interfaces on this thread; `(w, h)` are strictly positive.
    unsafe {
        let hr = (viewport.vtbl().ZoomToRect)(viewport.as_raw(), 0.0, 0.0, w as f32, h as f32, 0);
        if hr.is_err()
            && let Some(content) = content
        {
            let _ = (content.vtbl().SyncContentTransform)(
                content.as_raw(),
                IDENTITY_MATRIX.as_ptr(),
                IDENTITY_MATRIX.len() as u32,
            );
        }
    }
}

/// 2-vtable STA COM handler implementing `IDirectManipulationViewportEventHandler` (slot 0) and
/// `IDirectManipulationInteractionEventHandler` (slot 1).
#[repr(C)]
struct EventHandlerCom {
    vtbl_viewport: *const IDirectManipulationViewportEventHandlerVtbl,
    vtbl_interaction: *const IDirectManipulationInteractionEventHandlerVtbl,
    refs: AtomicU32,
    shared: Weak<RefCell<Shared>>,
}

const _: () = {
    assert!(offset_of!(EventHandlerCom, vtbl_viewport) == 0);
    assert!(offset_of!(EventHandlerCom, vtbl_interaction) == size_of::<usize>());
};

// SAFETY: `#[repr(C)]` with 2 contiguous vtable pointers starting at offset 0; heap-allocated via
// `Box::into_raw` with initial refcount 1; `IUnknown` maps to canonical slot 0.
unsafe impl ComServer for EventHandlerCom {
    fn ref_count(&self) -> &AtomicU32 {
        &self.refs
    }
    unsafe fn query_interface(this: *mut Self, iid: &Guid) -> Option<*mut c_void> {
        if *iid == IDirectManipulationViewportEventHandler::IID {
            Some(this.cast())
        } else if *iid == IDirectManipulationInteractionEventHandler::IID {
            // SAFETY: slot 1 is `vtbl_interaction` inside `Self`.
            Some(unsafe { this.cast::<*const c_void>().add(1) }.cast())
        } else {
            None
        }
    }
}

impl EventHandlerCom {
    const VTBL_VIEWPORT: IDirectManipulationViewportEventHandlerVtbl =
        IDirectManipulationViewportEventHandlerVtbl {
            base: iunknown_vtbl_for_slot::<Self, 0>(),
            OnViewportStatusChanged: Self::on_viewport_status_changed,
            OnViewportUpdated: Self::on_viewport_updated,
            OnContentUpdated: Self::on_content_updated,
        };
    const VTBL_INTERACTION: IDirectManipulationInteractionEventHandlerVtbl =
        IDirectManipulationInteractionEventHandlerVtbl {
            base: iunknown_vtbl_for_slot::<Self, 1>(),
            OnInteraction: Self::on_interaction,
        };

    fn create(shared: Weak<RefCell<Shared>>) -> ComPtr<IDirectManipulationViewportEventHandler> {
        let raw = Box::into_raw(Box::new(Self {
            vtbl_viewport: &Self::VTBL_VIEWPORT,
            vtbl_interaction: &Self::VTBL_INTERACTION,
            refs: AtomicU32::new(1),
            shared,
        }))
        .cast::<c_void>();
        // SAFETY: Non-null allocation starting with `VTBL_VIEWPORT`, refcount 1.
        unsafe { ComPtr::from_raw(raw).unwrap_unchecked() }
    }

    unsafe extern "system" fn on_viewport_status_changed(
        this: *mut c_void,
        _viewport: *mut c_void,
        current: i32,
        previous: i32,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let _ok = run_com_guarded(|| {
                // SAFETY: `this` is slot 0 of a live `EventHandlerCom`.
                let base = unsafe { &*base_from_slot::<Self, 0>(this) };
                let Some(shared) = base.shared.upgrade() else { return };
                let (reset, wake_hwnd) = {
                    let Ok(mut s) = shared.try_borrow_mut() else { return };
                    let was_polling = s.machine.should_poll();
                    let needs_reset = s.apply_event(Event::StatusChanged {
                        current: ViewportStatus::from_raw(current),
                        previous: ViewportStatus::from_raw(previous),
                    });
                    let reset = if needs_reset { s.reset_args() } else { None };
                    let wake_hwnd = if !was_polling && s.machine.should_poll() {
                        s.wake_pending = true;
                        s.com.as_ref().map(|c| c.hwnd)
                    } else {
                        None
                    };
                    (reset, wake_hwnd)
                };
                if let Some(reset) = reset {
                    reset_viewport_transform(&reset.viewport, reset.content.as_ref(), reset.size);
                }
                if let Some(hwnd) = wake_hwnd {
                    crate::platform::win32::paint_wake::request_internal_paint(hwnd);
                }
            });
            Ok(())
        })
    }

    unsafe extern "system" fn on_viewport_updated(
        _this: *mut c_void,
        _viewport: *mut c_void,
    ) -> HResult {
        HResult::S_OK
    }

    unsafe extern "system" fn on_content_updated(
        this: *mut c_void,
        _viewport: *mut c_void,
        content_raw: *mut c_void,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let _ok = run_com_guarded(|| {
                // SAFETY: `content_raw` is a borrowed `IDirectManipulationContent` for this call.
                let Some(content) =
                    (unsafe { ComPtr::<IDirectManipulationContent>::from_raw_borrowed(&content_raw) })
                else {
                    return;
                };
                let mut matrix = IDENTITY_MATRIX;
                // SAFETY: `content` is a valid STA COM pointer and `matrix` is a 6-float buffer.
                if unsafe {
                    (content.vtbl().GetContentTransform)(
                        content.as_raw(),
                        matrix.as_mut_ptr(),
                        matrix.len() as u32,
                    )
                }
                .is_err()
                {
                    return;
                }
                // SAFETY: `this` is slot 0 of a live `EventHandlerCom`.
                let base = unsafe { &*base_from_slot::<Self, 0>(this) };
                let Some(shared) = base.shared.upgrade() else { return };
                let Ok(mut s) = shared.try_borrow_mut() else { return };
                let _reset = s.apply_event(Event::ContentTransform(matrix));
            });
            Ok(())
        })
    }

    unsafe extern "system" fn on_interaction(
        this: *mut c_void,
        _viewport: *mut c_void,
        interaction: i32,
    ) -> HResult {
        if this.is_null() {
            return HResult::E_POINTER;
        }
        ffi_guard(|| {
            let _ok = run_com_guarded(|| {
                // SAFETY: `this` is slot 1 (`vtbl_interaction`) of a live `EventHandlerCom`.
                let base = unsafe { &*base_from_slot::<Self, 1>(this) };
                let Some(shared) = base.shared.upgrade() else { return };
                let wake_hwnd = {
                    let Ok(mut s) = shared.try_borrow_mut() else { return };
                    let was_polling = s.machine.should_poll();
                    let _reset = s.apply_event(Event::Interaction(
                        InteractionType::from_raw(interaction),
                    ));
                    if !was_polling && s.machine.should_poll() {
                        s.wake_pending = true;
                        s.com.as_ref().map(|c| c.hwnd)
                    } else {
                        None
                    }
                };
                if let Some(hwnd) = wake_hwnd {
                    crate::platform::win32::paint_wake::request_internal_paint(hwnd);
                }
            });
            Ok(())
        })
    }
}

/// Per-window RAII controller for Windows `IDirectManipulation` Precision Touchpad input.
/// Removes its `DM_POINTERHITTEST` subclass and drops all COM objects before balancing
/// `CoUninitialize` on `Drop` (or earlier on `WM_NCDESTROY`).
#[doc(hidden)] pub struct DirectManipulation {
    hwnd: HWND,
    shared: Rc<RefCell<Shared>>,
}

impl DirectManipulation {
    /// Installs DirectManipulation on `window`, or returns `None` (no subclass installed) on
    /// any COM/API failure so legacy `WM_MOUSEWHEEL` / `WM_MOUSEHWHEEL` stays active.
    #[doc(hidden)] pub fn install(window: &winit::window::Window) -> Option<Self> {
        let hwnd = crate::platform::win32::hwnd(window)?;
        if hwnd.is_null() {
            return None;
        }
        let apartment = Rc::new(ComApartment::enter()?);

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
            hook_installed: false,
            com: None,
        }));

        // SAFETY: `apartment` owns this thread's STA ref and is declared ahead of these COM
        // locals (and placed LAST in `ComObjects`), so every early `?` releases all COM objects
        // strictly before `CoUninitialize`.
        let mut com = unsafe {
            let manager: ComPtr<IDirectManipulationManager> =
                co_create(&CLSID_DIRECT_MANIPULATION_MANAGER, CLSCTX_INPROC_SERVER).ok()?;
            let mut um_raw = ptr::null_mut();
            let update_manager: ComPtr<IDirectManipulationUpdateManager> = take_out_ptr(
                (manager.vtbl().GetUpdateManager)(
                    manager.as_raw(),
                    &IDirectManipulationUpdateManager::IID,
                    &mut um_raw,
                ),
                um_raw,
            )
            .ok()?;
            let mut vp_raw = ptr::null_mut();
            let viewport: ComPtr<IDirectManipulationViewport> = take_out_ptr(
                (manager.vtbl().CreateViewport)(
                    manager.as_raw(),
                    ptr::null_mut(),
                    hwnd,
                    &IDirectManipulationViewport::IID,
                    &mut vp_raw,
                ),
                vp_raw,
            )
            .ok()?;
            ComObjects {
                hwnd,
                cookie: None,
                activated: false,
                enabled: false,
                content: None,
                viewport,
                update_manager,
                manager,
                apartment,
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
            (com.viewport.vtbl().ActivateConfiguration)(com.viewport.as_raw(), config).ok().ok()?;
            (com.viewport.vtbl().SetViewportOptions)(
                com.viewport.as_raw(),
                DIRECTMANIPULATION_VIEWPORT_OPTIONS_MANUALUPDATE,
            )
            .ok()
            .ok()?;

            let handler = EventHandlerCom::create(Rc::downgrade(&shared));
            let mut cookie = 0u32;
            (com.viewport.vtbl().AddEventHandler)(
                com.viewport.as_raw(),
                hwnd,
                handler.as_raw(),
                &mut cookie,
            )
            .ok()
            .ok()?;
            com.cookie = Some(cookie);

            let rect = RECT { left: 0, top: 0, right: initial_size.0, bottom: initial_size.1 };
            (com.viewport.vtbl().SetViewportRect)(com.viewport.as_raw(), &rect).ok().ok()?;

            let mut prim_raw = ptr::null_mut();
            if let Ok(primary) = take_out_ptr::<IDirectManipulationPrimaryContent>(
                (com.viewport.vtbl().GetPrimaryContent)(
                    com.viewport.as_raw(),
                    &IDirectManipulationPrimaryContent::IID,
                    &mut prim_raw,
                ),
                prim_raw,
            ) {
                let _ = (primary.vtbl().SetZoomBoundaries)(primary.as_raw(), MIN_ZOOM, MAX_ZOOM);
            }
            let mut content_raw = ptr::null_mut();
            com.content = take_out_ptr::<IDirectManipulationContent>(
                (com.viewport.vtbl().GetPrimaryContent)(
                    com.viewport.as_raw(),
                    &IDirectManipulationContent::IID,
                    &mut content_raw,
                ),
                content_raw,
            )
            .ok();

            (com.manager.vtbl().Activate)(com.manager.as_raw(), hwnd).ok().ok()?;
            com.activated = true;
            (com.viewport.vtbl().Enable)(com.viewport.as_raw()).ok().ok()?;
            com.enabled = true;
            let _ = (com.update_manager.vtbl().Update)(com.update_manager.as_raw(), ptr::null_mut());
        }

        shared.borrow_mut().com = Some(com);

        let hook: Rc<dyn Win32DirectManipulationHook> =
            Rc::new(DirectManipulationHook(Rc::clone(&shared)));
        if !window.set_win32_direct_manipulation_hook(Some(hook)) {
            let com = shared.borrow_mut().com.take();
            drop(com);
            return None;
        }
        shared.borrow_mut().hook_installed = true;
        Some(Self { hwnd, shared })
    }

    /// Whether DirectManipulation is currently armed, running, or coasting and needs a poll.
    #[doc(hidden)] pub fn should_poll(&self) -> bool {
        let Ok(s) = self.shared.try_borrow() else { return false };
        s.com.is_some() && (s.machine.should_poll() || !s.pending.is_empty())
    }

    /// Takes the one-shot wake flag raised when `DM_POINTERHITTEST` claimed a touchpad contact.
    #[doc(hidden)] pub fn take_wake(&self) -> bool {
        let Ok(mut s) = self.shared.try_borrow_mut() else { return false };
        std::mem::take(&mut s.wake_pending)
    }

    /// Drives `IDirectManipulationUpdateManager::Update(null)` and returns `(steps, keep_polling)`.
    #[doc(hidden)] pub fn poll(&self) -> (Vec<GestureStep>, bool) {
        let update_manager = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return (Vec::new(), false) };
            s.wake_pending = false;
            s.com.as_ref().map(|c| c.guard(c.update_manager.clone()))
        };
        if let Some(um) = update_manager {
            // SAFETY: live STA COM pointer on this thread; `RefCell` borrow was dropped above.
            let _ = unsafe { (um.value.vtbl().Update)(um.value.as_raw(), ptr::null_mut()) };
        }
        let Ok(mut s) = self.shared.try_borrow_mut() else { return (Vec::new(), false) };
        let _reset = s.apply_event(Event::PollTick);
        let steps = std::mem::take(&mut s.pending);
        let keep_polling = s.com.is_some() && s.machine.should_poll();
        (steps, keep_polling)
    }

    /// Updates the DirectManipulation viewport rect after a non-zero window resize.
    #[doc(hidden)] pub fn resize(&self, width: u32, height: u32) {
        let size = sanitize_viewport_size(width, height);
        let viewport = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return };
            if s.viewport_size == size { return; }
            s.viewport_size = size;
            s.com.as_ref().map(|c| c.guard(c.viewport.clone()))
        };
        if let Some(vp) = viewport {
            let rect = RECT { left: 0, top: 0, right: size.0, bottom: size.1 };
            // SAFETY: live STA COM viewport and strictly positive local `RECT`.
            let _ = unsafe { (vp.value.vtbl().SetViewportRect)(vp.value.as_raw(), &rect) };
        }
    }

    /// Stops any active manipulation and returns queued + cancelled `Ended` steps.
    #[doc(hidden)] pub fn cancel(&self) -> Vec<GestureStep> {
        let (viewport, steps) = {
            let Ok(mut s) = self.shared.try_borrow_mut() else { return Vec::new() };
            s.wake_pending = false;
            let _reset = s.apply_event(Event::Cancel);
            let vp = s.com.as_ref().map(|c| c.guard(c.viewport.clone()));
            (vp, std::mem::take(&mut s.pending))
        };
        if let Some(vp) = viewport {
            // SAFETY: live STA COM viewport on this thread.
            let _ = unsafe { (vp.value.vtbl().Stop)(vp.value.as_raw()) };
        }
        steps
    }
}

impl Drop for DirectManipulation {
    fn drop(&mut self) {
        let was_installed = self.shared.try_borrow_mut().ok().is_some_and(|mut s| {
            s.wake_pending = false;
            let _reset = s.apply_event(Event::Cancel);
            s.pending.clear();
            std::mem::take(&mut s.hook_installed)
        });
        if was_installed {
            let _ = set_hwnd_direct_manipulation_hook(self.hwnd as isize, None);
        }
        let com = self.shared.try_borrow_mut().ok().and_then(|mut s| s.com.take());
        drop(com);
    }
}

struct DirectManipulationHook(Rc<RefCell<Shared>>);

impl Win32DirectManipulationHook for DirectManipulationHook {
    fn on_pointer_hittest(&self, raw_hwnd: isize, wparam: usize, _lparam: isize) -> Win32HookOutcome {
        let hwnd = raw_hwnd as HWND;
        let mut handled = false;
        let ok = run_com_guarded(|| {
            let pointer_id = pointer_id_from_wparam(wparam);
            let pointer_type = crate::platform::win32::touch_input::query_pointer_type(pointer_id);
            if should_claim_pointer_type(pointer_type) {
                let viewport = self
                    .0
                    .try_borrow()
                    .ok()
                    .and_then(|s| s.com.as_ref().map(|c| c.guard(c.viewport.clone())));
                if let Some(vp) = viewport {
                    // SAFETY: live STA COM viewport; `pointer_id` came from `DM_POINTERHITTEST`.
                    if unsafe { (vp.value.vtbl().SetContact)(vp.value.as_raw(), pointer_id) }.is_ok() {
                        if let Ok(mut s) = self.0.try_borrow_mut() {
                            let _reset = s.apply_event(Event::ContactClaimed);
                            s.wake_pending = true;
                        }
                        crate::platform::win32::paint_wake::request_internal_paint(hwnd);
                        handled = true;
                    }
                }
            }
        });
        if ok && handled { Win32HookOutcome::Handled(0) } else { Win32HookOutcome::Pass }
    }

    fn on_ncdestroy(&self, _hwnd: isize) {
        let _ = run_com_guarded(|| {
            let com = self.0.try_borrow_mut().ok().and_then(|mut s| {
                s.hook_installed = false;
                s.wake_pending = false;
                s.pending.clear();
                s.com.take()
            });
            drop(com);
        });
    }
}

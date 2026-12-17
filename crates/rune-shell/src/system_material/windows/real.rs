//! Real Win32 / WinRT implementation of [`super::WindowsMaterialSeam`] behind
//! `feature = "windows-system-material"`.

#![allow(unsafe_code)]

#[doc(hidden)] pub mod composition;

use std::cell::RefCell;
use std::sync::OnceLock;

use rune_core::com::{ComPtr, HResult};
#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use crate::platform::win32::win_com::composition::ICompositionEffectBrush;
use crate::platform::win32::win_com::composition::{
    ICompositionBackdropBrush, ICompositor, IDispatcherQueueController, close_closable,
    create_host_backdrop_brush, has_dispatcher_queue_for_current_thread, new_compositor,
};

#[cfg(any(test, feature = "test-hooks"))]
#[allow(unused_imports)] use super::acrylic::{self, AcrylicRecipe};
use super::probe::{self, HostAvailability, HostProbeSeam};
use super::{ClipKind, Controller, EffectsPolicy, MaterialInputs, State, TintMode};
use crate::platform::win32::dcomp_handover::Handover;
use crate::system_material::{MaterialDraw, Mode};
use composition::{RealSeam, TargetState};

/// `DispatcherQueueOptions` from `dispatcherqueue.h`.
#[repr(C)]
struct DispatcherQueueOptions {
    dw_size: u32,
    thread_type: i32,
    apartment_type: i32,
}

/// `DQTYPE_THREAD_CURRENT` (associate a `DispatcherQueue` with the current UI thread).
const DQTYPE_THREAD_CURRENT: i32 = 2;
/// `DQTAT_COM_NONE` (UI thread COM apartment is already initialized by winit/OLE).
const DQTAT_COM_NONE: i32 = 0;

thread_local! {
    static DISPATCHER_QUEUE: RefCell<Option<ComPtr<IDispatcherQueueController>>> = const { RefCell::new(None) };
}

/// Ensures the current UI thread has a `DispatcherQueue`, loading `CoreMessaging.dll` from
/// System32 lazily on first use (never at startup, never for apps without materials).
fn ensure_dispatcher_queue() -> Result<(), String> {
    if DISPATCHER_QUEUE.with(|cell| cell.borrow().is_some()) {
        return Ok(());
    }
    // Reuse an existing thread DispatcherQueue if the host app already created one.
    if has_dispatcher_queue_for_current_thread() {
        return Ok(());
    }
    type CreateDqc = unsafe extern "system" fn(
        DispatcherQueueOptions,
        *mut *mut std::ffi::c_void,
    ) -> HResult;
    static CREATE_DQC: OnceLock<Result<CreateDqc, &'static str>> = OnceLock::new();
    let create = (*CREATE_DQC.get_or_init(|| {
        // SAFETY: `CoreMessaging.dll` stays loaded in the process-wide cache and
        // `CreateDispatcherQueueController` matches `dispatcherqueue.h`.
        unsafe {
            let lib = crate::platform::win32::load_system_dll("CoreMessaging.dll");
            if lib.is_null() {
                return Err("CoreMessaging.dll did not load from System32");
            }
            let Some(proc_addr) = rune_win32::Win32::System::LibraryLoader::GetProcAddress(
                lib,
                c"CreateDispatcherQueueController".as_ptr().cast(),
            ) else {
                return Err("CoreMessaging.dll has no CreateDispatcherQueueController export");
            };
            Ok(std::mem::transmute::<unsafe extern "system" fn() -> isize, CreateDqc>(proc_addr))
        }
    }))?;
    // SAFETY: calls the cached documented `CreateDispatcherQueueController` export.
    unsafe {
        let options = DispatcherQueueOptions {
            dw_size: size_of::<DispatcherQueueOptions>() as u32,
            thread_type: DQTYPE_THREAD_CURRENT,
            apartment_type: DQTAT_COM_NONE,
        };
        let mut raw = std::ptr::null_mut();
        create(options, &mut raw)
            .ok()
            .map_err(|e| format!("CreateDispatcherQueueController: {e}"))?;
        let Some(controller) = ComPtr::<IDispatcherQueueController>::from_raw(raw) else {
            return Err("CreateDispatcherQueueController returned null".into());
        };
        DISPATCHER_QUEUE.with(|cell| *cell.borrow_mut() = Some(controller));
        Ok(())
    }
}

/// Queries `DwmIsCompositionEnabled` (`dwmapi.h`). Synchronous, requires no COM init, and
/// returns `Ok(false)` or an `HRESULT` error on Session 0 / headless runners without DWM.
fn dwm_composition_enabled() -> Result<bool, String> {
    use rune_win32::Win32::Graphics::Dwm::DwmIsCompositionEnabled;
    use rune_win32::core::BOOL;
    let mut enabled: BOOL = 0;
    // SAFETY: `DwmIsCompositionEnabled` writes one Win32 `BOOL` and never blocks.
    let hr = unsafe { DwmIsCompositionEnabled(&raw mut enabled) };
    if hr >= 0 {
        Ok(enabled != 0)
    } else {
        Err(format!("0x{:08x}", hr as u32))
    }
}

struct RealProbeSeam;

impl HostProbeSeam for RealProbeSeam {
    type Compositor = ComPtr<ICompositor>;
    type BackdropBrush = ComPtr<ICompositionBackdropBrush>;

    fn windows_build(&mut self) -> Option<u32> {
        crate::platform::win32::dark_mode::windows_build()
    }

    fn dwm_composition_enabled(&mut self) -> Result<bool, String> {
        dwm_composition_enabled()
    }

    fn ensure_dispatcher_queue(&mut self) -> Result<(), String> {
        ensure_dispatcher_queue()
    }

    fn create_compositor(&mut self) -> Result<Self::Compositor, String> {
        new_compositor().map_err(|e| format!("Compositor::new: {e}"))
    }

    fn create_host_backdrop_brush(
        &mut self,
        compositor: &Self::Compositor,
    ) -> Result<Self::BackdropBrush, String> {
        create_host_backdrop_brush(compositor)
            .map_err(|e| format!("CreateHostBackdropBrush: {e}"))
    }

    fn close_backdrop_brush(&mut self, brush: Self::BackdropBrush) {
        close_closable(&brush).ok();
    }

    fn close_compositor(&mut self, compositor: Self::Compositor) {
        close_closable(&compositor).ok();
    }
}

#[cfg(any(test, feature = "test-hooks"))]
impl probe::AcrylicFactorySeam for RealProbeSeam {
    type EffectBrush = ComPtr<ICompositionEffectBrush>;

    fn create_acrylic_brush(
        &mut self,
        compositor: &Self::Compositor,
        backdrop: &Self::BackdropBrush,
        recipe: AcrylicRecipe,
    ) -> Result<Self::EffectBrush, String> {
        acrylic::winrt_graph::create_acrylic_brush(compositor, backdrop, recipe)
    }

    fn close_effect_brush(&mut self, brush: Self::EffectBrush) {
        close_closable(&brush).ok();
    }
}

static HOST_AVAILABILITY: OnceLock<HostAvailability> = OnceLock::new();

/// Single cached host-availability probe shared by production (`RealSeam`) and the live COM
/// tests. Runs lazily at most once per process, closes every COM object it creates, and never
/// panics or hangs.
#[doc(hidden)] pub fn probe_host() -> HostAvailability {
    HOST_AVAILABILITY
        .get_or_init(|| probe::probe_host_with(&mut RealProbeSeam))
        .clone()
}

/// Sets `DwmSetWindowAttribute(hwnd, DWMWA_USE_HOSTBACKDROPBRUSH, &enabled, 4)`.
fn set_dwm_host_backdrop(hwnd: isize, enabled: bool) -> Result<(), String> {
    use rune_win32::Win32::Foundation::HWND as SysHwnd;
    use rune_win32::Win32::Graphics::Dwm::{DWMWA_USE_HOSTBACKDROPBRUSH, DwmSetWindowAttribute};
    use rune_win32::core::BOOL;
    let value: BOOL = i32::from(enabled);
    // SAFETY: `hwnd` is a live top-level window owned by this thread; `value` is a 4-byte
    // Win32 `BOOL` matching documented `DWMWA_USE_HOSTBACKDROPBRUSH` (Windows 11 Build 22000+).
    let hr = unsafe {
        DwmSetWindowAttribute(
            hwnd as SysHwnd,
            DWMWA_USE_HOSTBACKDROPBRUSH as u32,
            (&raw const value).cast(),
            size_of::<BOOL>() as u32,
        )
    };
    if hr >= 0 {
        Ok(())
    } else {
        Err(format!("DwmSetWindowAttribute(DWMWA_USE_HOSTBACKDROPBRUSH={enabled}): 0x{:08x}", hr as u32))
    }
}

/// Per-window or per-overlay Windows 11 system-material host.
///
/// Lazily initializes zero WinRT or DWM resources until an eligible transparent window or
/// overlay actually renders an `El::system_material`.
#[doc(hidden)] pub struct Materials {
    controller: Controller,
    target: Option<TargetState>,
}

impl Default for Materials {
    fn default() -> Self {
        Self::new()
    }
}

impl Materials {
    #[doc(hidden)] pub fn new() -> Self {
        Self {
            controller: Controller::new(Mode::from_env(), ClipKind::from_env(), TintMode::from_env()),
            target: None,
        }
    }

    #[doc(hidden)] pub fn mode(&self) -> Mode {
        self.controller.mode()
    }

    /// Whether elements should skip their fallback fill and cut shadow holes for native visuals.
    #[doc(hidden)] pub fn native(&self) -> bool {
        self.controller.native()
    }

    /// Updates activation state after a frame build. Returns `true` if the host must rebuild
    /// this frame with the updated `native()` flag before rendering.
    #[doc(hidden)] pub fn update(
        &mut self,
        hwnd: Option<isize>,
        inputs: MaterialInputs,
        found: bool,
        handover: Option<&mut Handover>,
    ) -> bool {
        let mut seam = RealSeam { target: &mut self.target, handover };
        self.controller.update(hwnd, inputs, found, &mut seam)
    }

    /// Presents the swap chain first, then syncs pooled visuals to `draws` and commits.
    /// Returns `false` if a COM/DWM error forced a rollback to fallback fills.
    #[doc(hidden)] pub fn present(
        &mut self,
        draws: &[MaterialDraw],
        dark: bool,
        handover: Option<&mut Handover>,
        present: impl FnOnce(),
    ) -> bool {
        if !self.controller.native() {
            present();
            return true;
        }
        let mut seam = RealSeam { target: &mut self.target, handover };
        self.controller.present(draws, dark, &mut seam, present)
    }

    /// Handles an OS system-effects policy change event. Returns `true` if the host should redraw.
    #[doc(hidden)] pub fn on_policy_changed(
        &mut self,
        policy: EffectsPolicy,
        handover: Option<&mut Handover>,
    ) -> bool {
        let mut seam = RealSeam { target: &mut self.target, handover };
        self.controller.on_policy_changed(policy, &mut seam)
    }

    /// Cleanly tears down active visuals and returns `Handover` to `topmost = false`.
    #[doc(hidden)] pub fn teardown(&mut self, handover: Option<&mut Handover>) {
        let mut seam = RealSeam { target: &mut self.target, handover };
        self.controller.teardown(&mut seam);
    }

    /// Tears down active visuals on GPU device loss and clears any failure latch.
    #[doc(hidden)] pub fn on_device_loss(&mut self, handover: Option<&mut Handover>) {
        let mut seam = RealSeam { target: &mut self.target, handover };
        self.controller.on_device_loss(&mut seam);
    }
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn compile_all_acrylic_brushes() -> Result<usize, String> {
    probe::compile_all_acrylic_brushes_with(&mut RealProbeSeam)
}

#[cfg(any(test, feature = "test-hooks"))]
#[doc(hidden)] pub fn compile_acrylic_recipes(recipes: &[AcrylicRecipe]) -> Result<usize, String> {
    probe::compile_acrylic_recipes_with(&mut RealProbeSeam, recipes)
}

impl Drop for Materials {
    fn drop(&mut self) {
        if let Some(ts) = self.target.take() {
            ts.close();
        }
        if let State::Active { hwnd } = self.controller.state {
            // Best-effort clear during Drop; the HWND may already be tearing down.
            set_dwm_host_backdrop(hwnd, false).ok();
            self.controller.state = State::Idle;
        }
    }
}
